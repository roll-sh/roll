import { useLocation, useNavigate } from "@tanstack/react-router";
import { Check, Copy, Hash, History, Link2, StepBack, WrapText, X } from "lucide-react";
import { memo, useCallback, useEffect, useMemo, useRef, useState, useSyncExternalStore, type KeyboardEvent as KeyEvent, type PointerEvent, type ReactNode } from "react";
import { Link } from "@/components/link";
import { blameNote, blameRows, isBlameKey, type BlameRow } from "@/lib/blame";
import { MessageText } from "./message-text";
import { FindBar, firstVisibleLine, revealMatch, usePaintMatches } from "@/components/code/diff-find";
import { BLOCK, useRowWindow } from "@/components/code/diff-window";
import { findInText, matchFrom, type DiffQuery } from "@/lib/diff-search";
import { codeApi, type Blame } from "@/lib/code-api";
import { parseLines, type Lines } from "@/lib/line-spec";
import { authorName, firstLine, shortId } from "@/lib/code-names";
import type { Token } from "@/lib/highlight";
import { ago } from "@/lib/time";
import { useCopy } from "../ui";
import { blobHref, changesetHref } from "./paths";
import { SymbolPanel, wordAt } from "./symbol-panel";
import { isLetter } from "@/lib/letter-key";

type Range = [number, number] | null;

/** A line's names as the index reads them (ASCII, 3 characters or more), each once, at most 12. */
export function lineNames(line: string): string[] {
  const seen = new Set<string>();
  for (const m of line.matchAll(/[A-Za-z_$][\w$]*/g)) if (m[0].length >= 3 && seen.size < 12) seen.add(m[0]);
  return [...seen];
}

/** `r` on a line number with several names: one to look up, chosen with the arrows and Enter. */
function NamePicker({ names, at, onPick, onClose }: { names: string[]; at: { x: number; y: number }; onPick: (name: string) => void; onClose: () => void }) {
  const list = useRef<HTMLDivElement>(null);
  useEffect(() => {
    const before = document.activeElement instanceof HTMLElement ? document.activeElement : null;
    list.current?.querySelector<HTMLElement>("button")?.focus();
    return () => {
      if (before?.isConnected) before.focus({ preventScroll: true });
    };
  }, []);
  return (
    <div
      ref={list}
      role="menu"
      aria-label="Look up a name on this line"
      onKeyDown={(e) => {
        const items = [...(list.current?.querySelectorAll<HTMLElement>("button") ?? [])];
        const i = items.indexOf(document.activeElement as HTMLElement);
        if (e.key === "Escape") onClose();
        else if (e.key === "ArrowDown" || e.key === "ArrowUp") items[(i + (e.key === "ArrowDown" ? 1 : -1) + items.length) % items.length]?.focus();
        else return;
        e.preventDefault();
        e.stopPropagation();
      }}
      onBlur={(e) => !list.current?.contains(e.relatedTarget as Node) && onClose()}
      className="pop pop-in fixed z-40 flex max-h-[50vh] max-w-[calc(100vw-16px)] flex-col overflow-y-auto rounded-lg py-1 text-[12.5px] motion-reduce:animate-none"
      style={{ left: Math.max(8, at.x + 8), top: at.y }}
    >
      {names.map((n) => (
        <button key={n} type="button" role="menuitem" onClick={() => onPick(n)} className="px-3 py-1 text-left font-mono text-[12px] outline-none hover:bg-fg/[0.06] focus-visible:bg-fg/[0.06]">
          {n}
        </button>
      ))}
    </div>
  );
}

/** The name selected in `box`'s code, and where it is on screen; null for anything else. */
function selectedName(box: HTMLElement | null): { name: string; x: number; y: number } | null {
  const sel = typeof window.getSelection === "function" ? window.getSelection() : null;
  if (!box || !sel || sel.rangeCount === 0 || sel.isCollapsed) return null;
  const name = sel.toString().trim();
  const at = sel.anchorNode instanceof Element ? sel.anchorNode : sel.anchorNode?.parentElement;
  if (!/^[A-Za-z_$][\w$]{0,199}$/.test(name) || !at?.closest("td[data-l]") || !box.contains(at)) return null;
  const range = sel.getRangeAt(0);
  const r = typeof range.getBoundingClientRect === "function" ? range.getBoundingClientRect() : { left: 0, bottom: 0 };
  return { name, x: r.left, y: r.bottom };
}

/** Files longer than this draw only the blocks of rows near the screen. */
const WINDOW_FROM = 2_000;
/** A line's height (13 px at 1.7), the window's guess for a block it hasn't measured. */
const ROW_PX = 22;

/** `#L10` or `#L10-L20` → [10, 20]. */
function parseHash(hash: string): Range {
  const m = /^#L(\d+)(?:-L?(\d+))?$/.exec(hash);
  if (!m) return null;
  const a = Number(m[1]);
  const b = m[2] ? Number(m[2]) : a;
  return [Math.min(a, b), Math.max(a, b)];
}

const toHash = (r: Range) => (!r ? "" : r[0] === r[1] ? `#L${r[0]}` : `#L${r[0]}-L${r[1]}`);

/** A button in a file's toolbar; `TOOL_ON` when it's a switch that's on. */
export const TOOL =
  "inline-flex h-7 shrink-0 items-center gap-1.5 rounded-md px-2 text-[12px] text-muted outline-none transition-colors duration-150 hover:bg-fg/[0.06] hover:text-fg focus-visible:bg-fg/[0.06] focus-visible:text-fg";
export const TOOL_ON = "bg-fg/[0.08] text-fg";
/** The toolbar itself: it stays under the path bar while the file scrolls (`--files-top`, files-shell.tsx). */
export const TOOLBAR = "sticky top-[var(--files-top,0px)] z-[5] flex h-11 items-center gap-1 border-b border-line bg-bg/85 px-3 backdrop-blur-xl sm:px-4";

// Whether long lines wrap: this browser's choice, kept apart for prose (wrapped until said
// otherwise) and for code (not), since nobody wants the same answer for a licence and a source file.
const wrapChanged = new Set<() => void>();
const wrapKey = (prose: boolean) => `roll.code.wrap.${prose ? "prose" : "code"}`;
function readWrap(prose: boolean) {
  try {
    const v = localStorage.getItem(wrapKey(prose));
    return v == null ? prose : v === "1";
  } catch {
    return prose;
  }
}
function writeWrap(prose: boolean, on: boolean) {
  try {
    localStorage.setItem(wrapKey(prose), on ? "1" : "0");
  } catch {
    // Storage off: the choice lasts this page.
  }
  wrapChanged.forEach((f) => f());
}
const onWrap = (f: () => void) => {
  wrapChanged.add(f);
  return () => wrapChanged.delete(f);
};

const typing = (el: EventTarget | null) => el instanceof HTMLElement && (el.isContentEditable || /^(INPUT|TEXTAREA|SELECT)$/.test(el.tagName));

/**
 * A file with line numbers. Click a number to select a line, shift-click or drag down the numbers
 * for a range; the selection lives in the URL hash (`#L10-L20`) so it can be shared, a bar at the
 * foot of the window copies the lines or their permalink, Escape clears it, and `y` pins the URL to
 * a changeset, and `l` asks for a line (or a range) to go to. Long lines wrap or run off (`w`, kept per browser; `prose` wraps until told not to),
 * and where they run off the numbers stay put. Highlighted tokens come from the server; plain text
 * otherwise. With `blame`, a Blame switch (or `b`) adds a gutter naming the changeset that last
 * changed each run of lines.
 */
export function CodeLines({
  tokens,
  text,
  permalink,
  info,
  lead,
  actions,
  blame,
  symbols,
  prose = false,
}: {
  tokens: Token[][] | null;
  text: string;
  permalink: string | null;
  /** Left of the toolbar: lines, size, language. */
  info?: ReactNode;
  /** Before it: the switch between a file's views. */
  lead?: ReactNode;
  /** Extra toolbar buttons (Raw). */
  actions?: ReactNode;
  /** Where to read blame from; without it there's no Blame switch. */
  blame?: { repo: string; rev: string; path: string };
  /** The repo whose index answers ⌘/Ctrl-click on a name (where it's defined and used). */
  symbols?: string;
  /** Words rather than code (a licence, a text file): its lines wrap unless the viewer said otherwise. */
  prose?: boolean;
}) {
  const plain = useMemo(() => text.replace(/\n$/, "").split("\n"), [text]);
  const lines = useMemo(() => (tokens ? tokens.slice(0, plain.length) : plain), [tokens, plain]);
  const [range, setRange] = useState<Range>(null);
  const latest = useRef<Range>(null);
  // A line to scroll to and one to focus, once their rows are drawn (a long file draws only the
  // blocks of rows near the screen, and those holding the selection or the keyboard's line).
  const scrollTo = useRef<number | null>(null);
  const focusTo = useRef<number | null>(null);
  const anchor = useRef<number | null>(null);
  const dragging = useRef(false);
  const { copied, copy } = useCopy();
  const [jumping, setJumping] = useState(false);
  const [lookup, setLookup] = useState<{ name: string; x: number; y: number } | null>(null);
  const [picking, setPicking] = useState<{ names: string[]; x: number; y: number } | null>(null);
  const closeLookup = useCallback(() => setLookup(null), []);
  /** Where the keyboard was before `l`: it goes back there if nothing was asked for. */
  const before = useRef<HTMLElement | null>(null);
  const wrap = useSyncExternalStore(
    onWrap,
    () => readWrap(prose),
    () => prose,
  );

  // The selection is the address's: on load, on a typed hash, and on a navigation to this file at a
  // line (the finder's `path:40` while the file is open), which fires no `hashchange`. Lines past
  // the end are the last line.
  const routed = useLocation({ select: (l) => l.hash });
  const count = plain.length;
  useEffect(() => {
    // The router's hash is ahead of `window.location` when it moves (the effect runs before it lands there).
    const read = (scroll: boolean, hash = window.location.hash) => {
      const asked = parseHash(hash);
      const r: Range = asked && [Math.min(asked[0], count), Math.min(asked[1], count)];
      if (latest.current && r && latest.current[0] === r[0] && latest.current[1] === r[1]) return;
      latest.current = r;
      setRange(r);
      if (r && scroll) scrollTo.current = r[0];
    };
    read(true, routed ? `#${routed}` : window.location.hash);
    const onHash = () => read(false);
    window.addEventListener("hashchange", onHash);
    return () => window.removeEventListener("hashchange", onHash);
  }, [routed, count]);

  /** The selection, in the address too once it's settled (a drag writes it when it ends). */
  const show = useCallback((r: Range, settled: boolean) => {
    latest.current = r;
    setRange(r);
    if (settled) window.history.replaceState(window.history.state, "", `${window.location.pathname}${window.location.search}${toHash(r)}`);
  }, []);
  const select = useCallback(
    (n: number, extend: boolean, settled = true) => {
      if (!extend || anchor.current == null) anchor.current = n;
      show([Math.min(anchor.current, n), Math.max(anchor.current, n)], settled);
    },
    [show],
  );

  const selected = !!range;
  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if (e.metaKey || e.ctrlKey || e.altKey || typing(e.target)) return;
      if (e.key === "w") {
        e.preventDefault();
        writeWrap(prose, !readWrap(prose));
      } else if (e.key === "l") {
        e.preventDefault();
        before.current = document.activeElement instanceof HTMLElement ? document.activeElement : null;
        setJumping(true);
      } else if (e.key === "r" && symbols) {
        // A name selected in the code (a double click, shift and the arrows): where it's defined and used.
        const p = selectedName(box.current);
        if (!p) return;
        e.preventDefault();
        setLookup(p);
      } else if (e.key === "Escape" && selected) show(null, true);
    };
    const onUp = () => {
      if (!dragging.current) return;
      dragging.current = false;
      show(latest.current, true);
    };
    window.addEventListener("keydown", onKey);
    window.addEventListener("pointerup", onUp);
    return () => {
      window.removeEventListener("keydown", onKey);
      window.removeEventListener("pointerup", onUp);
    };
  }, [prose, selected, show, symbols]);
  // On a touch screen, a name a long press selected gets a button by it (there's no ⌘-click or `r`).
  const [touchPick, setTouchPick] = useState<{ name: string; x: number; y: number } | null>(null);
  useEffect(() => {
    if (!symbols || typeof window.matchMedia !== "function" || !window.matchMedia("(any-pointer: coarse)").matches) return;
    // A new pick only when it changed: dragging a selection's handle fires this many times a second.
    const onSelect = () => {
      const p = selectedName(box.current);
      setTouchPick((was) => (was?.name === p?.name && was?.x === p?.x && was?.y === p?.y ? was : p));
    };
    // It sits by the name: scrolling away hides it until the selection moves again.
    const onScroll = () => setTouchPick(null);
    document.addEventListener("selectionchange", onSelect);
    window.addEventListener("scroll", onScroll, true);
    return () => {
      document.removeEventListener("selectionchange", onSelect);
      window.removeEventListener("scroll", onScroll, true);
    };
  }, [symbols]);

  const bl = useBlame(blame, lines.length);
  // The numbers are one tab stop (a roving one): the selection's first line, else the line the
  // arrows last moved to, else the first. ↑ ↓ (shift: extend the selection), Page Up/Down, Home and
  // End move it, Enter selects.
  const [stop, setStop] = useState(1);
  const from = range?.[0];
  useEffect(() => {
    if (from) setStop(from);
  }, [from]);
  const onKeys = (e: KeyEvent<HTMLTableElement>) => {
    const cell = e.target instanceof Element ? e.target.closest<HTMLElement>("td[data-n]") : null;
    if (!cell || e.metaKey || e.ctrlKey || e.altKey) return;
    const n = Number(cell.dataset.n);
    if (e.key === "r" && symbols && !e.shiftKey) {
      // From a focused line number: the line's names to choose from (one opens at once).
      const names = lineNames(plain[n - 1] ?? "");
      if (!names.length) return;
      e.preventDefault();
      e.stopPropagation();
      const r = cell.getBoundingClientRect();
      if (names.length === 1) setLookup({ name: names[0], x: r.right, y: r.top });
      else setPicking({ names, x: r.right, y: r.top });
      return;
    }
    const step: Record<string, number> = { ArrowDown: 1, ArrowUp: -1, PageDown: 20, PageUp: -20, Home: -Infinity, End: Infinity };
    if (!(e.key in step)) return;
    e.preventDefault();
    const next = Math.min(lines.length, Math.max(1, n + step[e.key]));
    if (e.shiftKey && (e.key === "ArrowDown" || e.key === "ArrowUp")) {
      if (anchor.current == null || !range) anchor.current = n;
      select(next, true);
    }
    setStop(next);
    focusTo.current = next;
    // A line that isn't drawn yet (End on a long file) is scrolled to once it is.
    if (!document.getElementById(`L${next}`)) scrollTo.current = next;
    // Drawn already when it's near; otherwise once its block is (the effect below).
    document.getElementById(`L${next}`)?.querySelector<HTMLElement>("td[data-n] a")?.focus();
  };
  const jump = useCallback(
    ([a, b]: Lines) => {
      setJumping(false);
      setStop(a);
      anchor.current = a;
      show([a, b], true);
      scrollTo.current = a;
      // The keyboard goes on from the line it asked for.
      focusTo.current = a;
    },
    [show],
  );
  // Past WINDOW_FROM lines, only the blocks near the screen hold their rows (the diff's window).
  const windowed = lines.length > WINDOW_FROM;
  // Which the browser's find can't see past: ⌘F finds in the file's text instead (the diff's find),
  // painting matches on the rows drawn and drawing the block of the one stepped to.
  const [finding, setFinding] = useState(false);
  const [query, setQuery] = useState<DiffQuery>({ text: "", caseSensitive: false });
  const [at, setAt] = useState(0);
  const findInput = useRef<HTMLInputElement>(null);
  const box = useRef<HTMLDivElement | null>(null);
  const matches = useMemo(() => (finding ? findInText(plain, query) : []), [finding, plain, query]);
  const current = matches[at] ?? null;
  const revealing = useRef(false);
  useEffect(() => {
    if (!windowed) return;
    const mac = /Mac|iPhone|iPad/.test(navigator.platform);
    const onFind = (e: KeyboardEvent) => {
      // The platform's own find key alone (⌘F on a Mac, Ctrl+F elsewhere): not ⌘⇧F, not Ctrl-F
      // (forward a character) on a Mac. Pressed again in the bar, it's the browser's find.
      if (!(mac ? e.metaKey : e.ctrlKey) || e.shiftKey || e.altKey || !isLetter(e, "f")) return;
      if (document.activeElement === findInput.current) return;
      if (typing(e.target)) return;
      e.preventDefault();
      setFinding(true);
      requestAnimationFrame(() => findInput.current?.select());
    };
    window.addEventListener("keydown", onFind);
    return () => window.removeEventListener("keydown", onFind);
  }, [windowed]);
  const ask = (q: DiffQuery) => {
    setQuery(q);
    const here = box.current ? firstVisibleLine(box.current) : null;
    setAt(matchFrom(findInText(plain, q), 0, here?.[1] ?? 0));
    revealing.current = true;
  };
  const step = (by: 1 | -1) => {
    if (!matches.length) return;
    setAt((i) => (i + by + matches.length) % matches.length);
    revealing.current = true;
  };
  usePaintMatches(box, matches, current);
  const r0 = range?.[0];
  const r1 = range?.[1];
  const matchLine = current?.line;
  const forced = useMemo(() => {
    const s = new Set<number>([Math.floor((stop - 1) / BLOCK)]);
    if (r0 && r1) for (let b = Math.floor((r0 - 1) / BLOCK); b <= Math.floor((r1 - 1) / BLOCK) && s.size < 64; b++) s.add(b);
    if (matchLine != null) s.add(Math.floor(matchLine / BLOCK));
    return s;
  }, [stop, r0, r1, matchLine]);
  const win = useRowWindow(forced, ROW_PX, `${wrap}:${!!bl.rows}`);
  useEffect(() => {
    // The match stepped to, once its row is drawn.
    if (revealing.current && current && box.current && revealMatch(box.current, current)) revealing.current = false;
    if (scrollTo.current != null) {
      const row = document.getElementById(`L${scrollTo.current}`);
      if (row) {
        row.scrollIntoView({ block: "center" });
        scrollTo.current = null;
      }
    }
    if (focusTo.current != null) {
      const a = document.getElementById(`L${focusTo.current}`)?.querySelector<HTMLElement>("td[data-n] a");
      if (a) {
        a.focus({ preventScroll: true });
        focusTo.current = null;
      }
    }
  });
  // Numbers that stay put matter only where lines run off, and the blame gutter is left of them.
  const pin = !wrap && !bl.rows;

  const onDown = (e: PointerEvent<HTMLTableElement>) => {
    const cell = e.target instanceof Element ? e.target.closest<HTMLElement>("td[data-n]") : null;
    if (!cell || e.button !== 0) return;
    // A drag down the numbers selects lines, not their text.
    e.preventDefault();
    dragging.current = true;
    select(Number(cell.dataset.n), e.shiftKey, false);
  };
  const onOver = (e: PointerEvent<HTMLTableElement>) => {
    if (!dragging.current) return;
    const row = e.target instanceof Element ? e.target.closest("tr") : null;
    const n = row ? Number(row.id.slice(1)) : 0;
    if (n) select(n, true, false);
  };

  return (
    <div className="min-w-0">
      <div className={TOOLBAR}>
        {lead}
        <div className="mr-auto min-w-0 pl-1 font-mono text-[11.5px] text-subtle">{info}</div>
        <button
          type="button"
          onClick={() => writeWrap(prose, !wrap)}
          aria-pressed={wrap}
          aria-label="Wrap"
          className={`${TOOL} ${wrap ? TOOL_ON : ""}`}
          title={wrap ? "Let long lines run off (w)" : "Wrap long lines (w)"}
        >
          <WrapText className="size-3.5" />
          <span className="max-sm:hidden">Wrap</span>
        </button>
        {blame && <BlameToggle on={bl.on} onToggle={bl.toggle} />}
        <button
          type="button"
          onClick={() => {
            before.current = document.activeElement instanceof HTMLElement ? document.activeElement : null;
            setJumping(true);
          }}
          aria-label="Go to line"
          aria-expanded={jumping}
          className={`${TOOL} px-1.5`}
          title="Go to line (l)"
        >
          <Hash className="size-3.5" />
        </button>
        {actions}
        {permalink && (
          <button
            type="button"
            onClick={() => copy("link", `${window.location.origin}${permalink}${toHash(range)}`)}
            aria-label="Permalink"
            className={TOOL}
            title="Copy a link to this file as it is now (y pins the URL)"
          >
            {copied === "link" ? <Check className="size-3.5 text-ok" /> : <Link2 className="size-3.5" />}
            <span className="max-sm:hidden">Permalink</span>
          </button>
        )}
        <button type="button" onClick={() => copy("code", text)} aria-label="Copy" className={TOOL} title="Copy the file">
          {copied === "code" ? <Check className="size-3.5 text-ok" /> : <Copy className="size-3.5" />}
          <span className="max-sm:hidden">Copy</span>
        </button>
        {jumping && (
          <GoToLine
            max={lines.length}
            onGo={jump}
            onClose={() => {
              setJumping(false);
              if (before.current?.isConnected) before.current.focus({ preventScroll: true });
            }}
          />
        )}
      </div>
      <BlameNoteBar blame={bl} />
      {/* Fixed at the window's foot, but first after the toolbar for Tab: a long file's lines don't stand before it. */}
      {touchPick && symbols && !lookup && (
        <button
          type="button"
          onPointerDown={(e) => e.preventDefault()}
          onClick={() => {
            setLookup(touchPick);
            setTouchPick(null);
          }}
          className="pop pop-in fixed z-30 rounded-full px-3 py-1.5 text-[12.5px] motion-reduce:animate-none"
          style={{ left: Math.max(8, touchPick.x - 60), top: touchPick.y + 8 }}
        >
          Where it&apos;s used
        </button>
      )}
      {picking && (
        <NamePicker
          names={picking.names}
          at={picking}
          onPick={(name) => {
            setPicking(null);
            setLookup({ name, x: picking.x, y: picking.y });
          }}
          onClose={() => setPicking(null)}
        />
      )}
      {lookup && symbols && <SymbolPanel repo={symbols} name={lookup.name} at={{ x: lookup.x, y: lookup.y }} onClose={closeLookup} />}
      {range && (
        <div role="toolbar" aria-label="Selected lines" className="pop pop-in fixed bottom-6 left-1/2 z-30 flex -translate-x-1/2 items-center gap-0.5 rounded-full py-1 pr-1 pl-1 text-[12.5px] motion-reduce:animate-none sm:pl-4">
          <span className="mr-2 font-mono text-[12px] whitespace-nowrap text-muted tabular-nums max-sm:hidden">{range[0] === range[1] ? `Line ${range[0]}` : `Lines ${range[0]}–${range[1]}`}</span>
          <button type="button" onClick={() => copy("lines", plain.slice(range[0] - 1, range[1]).join("\n"))} className={`${TOOL} rounded-full`}>
            {copied === "lines" ? <Check className="size-3.5 text-ok" /> : <Copy className="size-3.5" />}
            Copy {range[0] === range[1] ? "line" : "lines"}
          </button>
          <button
            type="button"
            onClick={() => copy("lines-link", `${window.location.origin}${permalink ?? window.location.pathname}${toHash(range)}`)}
            className={`${TOOL} rounded-full`}
          >
            {copied === "lines-link" ? <Check className="size-3.5 text-ok" /> : <Link2 className="size-3.5" />}
            Copy {permalink ? "permalink" : "link"}
          </button>
          <button type="button" onClick={() => show(null, true)} aria-label="Clear the selection" title="Clear the selection (esc)" className={`${TOOL} rounded-full px-1.5`}>
            <X className="size-3.5" />
          </button>
        </div>
      )}
      {finding && (
        <FindBar
          query={query}
          onQuery={ask}
          count={matches.length}
          current={at}
          onStep={step}
          onClose={() => {
            setFinding(false);
            setQuery({ text: "", caseSensitive: false });
          }}
          input={findInput}
          label="Find in file"
          top="top-[calc(var(--files-top,0px)+3.25rem)] pr-3 sm:pr-4"
        />
      )}
      <div
        ref={(el) => {
          box.current = el;
          win.frame(el);
        }}
        className={`py-3 ${wrap ? "" : "overflow-x-auto"}`}
      >
        <table
          className="code w-full border-separate border-spacing-0 font-mono text-[13px] leading-[1.7] [tab-size:4]"
          onPointerDown={onDown}
          onPointerOver={onOver}
          onKeyDown={onKeys}
          onClick={(e) => {
            // ⌘/Ctrl-click a name: where it's defined and the files that use it.
            if (!symbols || !(e.metaKey || e.ctrlKey) || !(e.target instanceof Element) || !e.target.closest("td[data-l]")) return;
            const name = wordAt(e.clientX, e.clientY);
            if (!name) return;
            e.preventDefault();
            setLookup({ name, x: e.clientX, y: e.clientY });
          }}
        >
          {Array.from({ length: windowed ? Math.ceil(lines.length / BLOCK) : 1 }, (_, b) => {
            const start = windowed ? b * BLOCK : 0;
            const end = windowed ? Math.min(start + BLOCK, lines.length) : lines.length;
            if (windowed && !win.live(b))
              return (
                <tbody key={b} ref={win.block(b)}>
                  <tr aria-hidden style={{ height: win.height(b, end - start) }}>
                    <td colSpan={bl.rows ? 3 : 2} />
                  </tr>
                </tbody>
              );
            return (
              <tbody key={b} ref={windowed ? win.block(b) : undefined} data-live={windowed ? "1" : undefined}>
                {lines.slice(start, end).map((line, j) => {
                  const i = start + j;
                  return (
                    <Line
                      key={i}
                      n={i + 1}
                      line={line}
                      on={!!range && i + 1 >= range[0] && i + 1 <= range[1]}
                      stop={i + 1 === Math.min(stop, lines.length)}
                      wrap={wrap}
                      pin={pin}
                      blamed={!!bl.rows}
                      row={bl.rows?.[i]}
                      repo={blame?.repo ?? ""}
                      path={blame?.path ?? ""}
                      now={bl.now}
                      select={select}
                    />
                  );
                })}
              </tbody>
            );
          })}
        </table>
      </div>
    </div>
  );
}

/** `l`: a line or a range to go to (`12`, `12-20`), selected and scrolled to; Escape or leaving closes it. */
function GoToLine({ max, onGo, onClose }: { max: number; onGo: (r: Lines) => void; onClose: () => void }) {
  const [typed, setTyped] = useState("");
  const r = parseLines(typed, max);
  return (
    <form
      role="dialog"
      aria-label="Go to line"
      onSubmit={(e) => {
        e.preventDefault();
        if (r) onGo(r);
      }}
      className="pop pop-in absolute top-full right-3 z-20 mt-1.5 flex items-center gap-1 rounded-lg py-1 pr-1 pl-3 text-[12.5px] motion-reduce:animate-none sm:right-4"
    >
      <input
        autoFocus
        value={typed}
        onChange={(e) => setTyped(e.target.value)}
        onKeyDown={(e) => e.key === "Escape" && onClose()}
        onBlur={onClose}
        inputMode="numeric"
        aria-label={`Line, 1 to ${max}`}
        placeholder={`Go to line (1–${max.toLocaleString("en-US")})`}
        spellCheck={false}
        autoComplete="off"
        className="w-44 bg-transparent font-mono text-[12px] outline-none placeholder:font-sans placeholder:text-subtle"
      />
      <button type="submit" disabled={!r} onMouseDown={(e) => e.preventDefault()} className={`${TOOL} disabled:opacity-40`}>
        Go
      </button>
    </form>
  );
}

/** One line: drawn again only when it's selected or unselected, or the view around it changes. */
const Line = memo(function Line({
  n,
  line,
  on,
  stop,
  wrap,
  pin,
  blamed,
  row,
  repo,
  path,
  now,
  select,
}: {
  n: number;
  line: string | Token[];
  on: boolean;
  /** The numbers' one tab stop. */
  stop: boolean;
  wrap: boolean;
  pin: boolean;
  blamed: boolean;
  row: BlameRow | undefined;
  repo: string;
  path: string;
  now: number;
  select: (n: number, extend: boolean) => void;
}) {
  return (
    <tr id={`L${n}`} data-selected={on || undefined} className={`group/line scroll-mt-56 ${on ? "bg-accent/[0.1]" : "hover:bg-fg/[0.035]"}`}>
      {blamed && <BlameCell row={row} repo={repo} path={path} now={now} first={n === 1} />}
      <td
        data-n={n}
        className={`w-0 cursor-pointer pr-4 pl-5 text-right align-top text-[12px] leading-[inherit] select-none sm:pl-6 ${pin ? "sticky left-0 z-[1]" : ""} ${
          on
            ? `text-fg shadow-[inset_2px_0_0_var(--accent)] ${pin ? "bg-[color-mix(in_srgb,var(--accent)_10%,var(--bg))]" : ""}`
            : `text-subtle/70 group-hover/line:text-muted ${pin ? "bg-bg" : ""}`
        }`}
      >
        <a
          href={`#L${n}`}
          tabIndex={stop ? 0 : -1}
          onClick={(e) => {
            e.preventDefault();
            // The pointer selected on its way down; the keyboard (Enter on the number) selects here.
            if (e.detail === 0) select(n, e.shiftKey);
          }}
          className="block min-w-[3ch] leading-[calc(13px*1.7)] tabular-nums outline-none hover:text-fg focus-visible:text-fg focus-visible:underline"
        >
          {n}
        </a>
      </td>
      <td data-l={`0:${n - 1}`} className={`pr-8 pl-2 ${wrap ? "whitespace-pre-wrap [overflow-wrap:anywhere]" : "whitespace-pre"}`}>
        {typeof line === "string"
          ? line || " "
          : line.length === 0
            ? " "
            : line.map((t, j) =>
                t.c ? (
                  <span key={j} className={t.c}>
                    {t.t}
                  </span>
                ) : (
                  t.t
                ),
              )}
      </td>
    </tr>
  );
});

// ── blame ──

export interface BlameState {
  on: boolean;
  toggle: () => void;
  /** One row per line while blame is on and loaded (and the file isn't binary). */
  rows: BlameRow[] | null;
  data: Blame | null;
  error: string | null;
  note: string | null;
  now: number;
}

/**
 * Blame for one file, read when first switched on (and again when the file changes). `b` toggles it
 * unless the user is typing. It's in the address (`?blame=1`, GitHub's blame page): a link or a
 * reload opens the file with it on.
 */
export function useBlame(blame: { repo: string; rev: string; path: string } | undefined, lines: number): BlameState {
  const asked = useLocation({ select: (l) => (l.search as Record<string, unknown>).blame === "1" });
  const [on, setOn] = useState(!!blame && asked);
  // The address moving on its own (Back to it without `?blame=1`) turns it on or off with it.
  useEffect(() => {
    if (blame) setOn(asked);
    // Only the address: `blame` is a new object on every draw.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [asked]);
  const navigate = useNavigate();
  const first = useRef(true);
  useEffect(() => {
    if (first.current) return void (first.current = false);
    void navigate({ to: ".", search: (s: Record<string, unknown>) => ({ ...s, blame: on ? "1" : undefined }), hash: (h?: string) => h ?? "", replace: true, resetScroll: false, hashScrollIntoView: false });
  }, [on, navigate]);
  const [data, setData] = useState<Blame | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [bRepo, bRev, bPath] = [blame?.repo, blame?.rev, blame?.path];
  useEffect(() => {
    setData(null);
    setError(null);
  }, [bRepo, bRev, bPath]);
  useEffect(() => {
    if (!bRepo || !bRev || !bPath || !on || data) return;
    let alive = true;
    codeApi.blame(bRepo, bRev, bPath).then(
      (b) => alive && (setData(b), setError(null)),
      (e) => alive && setError(e instanceof Error ? e.message : String(e)),
    );
    return () => {
      alive = false;
    };
  }, [bRepo, bRev, bPath, on, data]);
  const enabled = !!blame;
  useEffect(() => {
    if (!enabled) return;
    const onKey = (e: KeyboardEvent) => {
      if (!isBlameKey(e, e.target as HTMLElement | null)) return;
      e.preventDefault();
      setOn((v) => !v);
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [enabled]);
  const rows = useMemo(() => (on && data && !data.binary ? blameRows(data, lines) : null), [on, data, lines]);
  const toggle = useCallback(() => setOn((v) => !v), []);
  // Ages are as of when the blame was read: the same number on every draw, so lines aren't drawn again for it.
  const now = useMemo(() => Date.now() / 1000, [data]);
  return { on, toggle, rows, data, error, note: on && data ? blameNote(data) : null, now };
}

export function BlameToggle({ on, onToggle }: { on: boolean; onToggle: () => void }) {
  return (
    <button
      type="button"
      onClick={onToggle}
      aria-pressed={on}
      aria-label="Blame"
      className={`${TOOL} ${on ? TOOL_ON : ""}`}
      title="Who last changed each line (b)"
    >
      <History className="size-3.5" />
      <span className="max-sm:hidden">Blame</span>
    </button>
  );
}

/** Loading, errors, and the notes for binary files and truncated history. */
export function BlameNoteBar({ blame }: { blame: BlameState }) {
  if (!blame.on || (!blame.error && !blame.note && blame.data)) return null;
  return (
    <p className="border-b border-line px-5 py-1.5 text-[11px] text-subtle sm:px-6">
      {blame.error ? <span className="text-danger">{blame.error}</span> : !blame.data ? <span className="shimmer">Reading history…</span> : blame.note}
    </p>
  );
}

/**
 * The gutter cell: the changeset, author and age at the start of each run, in alternating bands,
 * and a link to the file's blame just before that changeset (where it didn't add the file).
 */
export function BlameCell({ row, repo, path, now, first }: { row: BlameRow | undefined; repo: string; path: string; now: number; first: boolean }) {
  return (
    <td
      data-band={row?.band || undefined}
      data-run={(row?.first && !first) || undefined}
      className={`w-0 max-w-72 min-w-56 border-r border-line pr-3 pl-5 align-top text-[11px] leading-[calc(13px*1.7)] whitespace-nowrap select-none sm:pl-6 ${row?.band ? "bg-fg/[0.03]" : ""} ${
        row?.first && !first ? "border-t border-t-line/60" : ""
      }`}
    >
      {row?.first && row.range ? (
        <span className="flex items-center gap-1">
          <Link
            href={changesetHref(repo, row.range.changeset)}
            title={`${firstLine(row.range.message) || "(no message)"}\n${authorName(row.range.author)} · ${shortId(row.range.changeset)}`}
            className="flex min-w-0 flex-1 items-center gap-2 text-subtle transition hover:text-fg"
          >
            <span className="text-muted">{shortId(row.range.changeset)}</span>
            {row.alone && firstLine(row.range.message) ? (
              <span title={row.range.author.name} className="min-w-0 flex-1 truncate font-sans">{firstLine(row.range.message)}</span>
            ) : (
              <span title={row.range.author.name} className="min-w-0 flex-1 truncate font-sans">{authorName(row.range.author)}</span>
            )}
            <span className="shrink-0 font-sans">{ago(row.range.time, now)}</span>
          </Link>
          {row.range.before ? (
            <Link
              href={`${blobHref(repo, row.range.before, row.range.before_path ?? path)}?blame=1#L${row.range.start}`}
              rel="nofollow"
              aria-label={`Blame before ${shortId(row.range.changeset)}`}
              title={`Blame the file before ${shortId(row.range.changeset)}`}
              className="grid size-5 shrink-0 place-items-center rounded text-subtle hover:bg-fg/[0.06] hover:text-fg"
            >
              <StepBack className="size-3.5" strokeWidth={1.5} />
            </Link>
          ) : (
            <span className="size-5 shrink-0" />
          )}
        </span>
      ) : row?.second && row.range && firstLine(row.range.message) ? (
        // The run's message under its changeset, each `#N` in it linked.
        // Only its `#N` and web addresses are links: the run's first line is the changeset's.
        <span className="block truncate pr-6 font-sans text-subtle">
          <MessageText text={firstLine(row.range.message)} repo={repo} />
        </span>
      ) : null}
    </td>
  );
}
