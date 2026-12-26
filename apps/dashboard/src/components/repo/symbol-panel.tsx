import { X } from "lucide-react";
import { useEffect, useRef, useState, type ReactNode } from "react";
import { Link } from "@/components/link";
import { Connecting } from "@/components/loading";
import { codeApi, INDEXING, isIndexing, type SymbolLookup } from "@/lib/code-api";
import { blobHref } from "./paths";

/**
 * Where a name is defined and the files that use it (⌘/Ctrl-click a name in a file), from the
 * default branch's index: a small floating panel by the click, each place a link to its line.
 */
export function SymbolPanel({ repo, name, at, onClose }: { repo: string; name: string; at: { x: number; y: number }; onClose: () => void }) {
  const [found, setFound] = useState<SymbolLookup | null>(null);
  const [error, setError] = useState<string | null>(null);
  const panel = useRef<HTMLDivElement>(null);
  useEffect(() => {
    let live = true;
    setFound(null);
    setError(null);
    codeApi.symbol(repo, name).then(
      (s) => live && setFound(s),
      (e) => live && setError(isIndexing(e) ? INDEXING : e instanceof Error ? e.message : String(e)),
    );
    return () => {
      live = false;
    };
  }, [repo, name]);
  useEffect(() => {
    // The keyboard comes here, and goes back where it was when the panel closes.
    const before = document.activeElement instanceof HTMLElement ? document.activeElement : null;
    panel.current?.focus({ preventScroll: true });
    // Escape closes this alone (in the capture phase: the file's own Escape would clear its selection).
    const onKey = (e: KeyboardEvent) => {
      if (e.key !== "Escape") return;
      e.stopPropagation();
      e.preventDefault();
      onClose();
    };
    const onDown = (e: PointerEvent) => panel.current && !panel.current.contains(e.target as Node) && onClose();
    // It sits by the click: scrolling the page away from it closes it.
    const onScroll = (e: Event) => !(e.target instanceof Node && panel.current?.contains(e.target)) && onClose();
    window.addEventListener("keydown", onKey, true);
    window.addEventListener("pointerdown", onDown);
    window.addEventListener("scroll", onScroll, true);
    return () => {
      window.removeEventListener("keydown", onKey, true);
      window.removeEventListener("pointerdown", onDown);
      window.removeEventListener("scroll", onScroll, true);
      if (before?.isConnected) before.focus({ preventScroll: true });
    };
  }, [onClose]);
  // By the click, kept inside the window.
  const width = 360;
  const [vw, vh] = typeof window === "undefined" ? [1024, 768] : [window.innerWidth, window.innerHeight];
  const left = Math.max(8, Math.min(at.x, vw - width - 8));
  // Below the click in the window's top half, above it in the bottom half.
  const place = at.y < vh / 2 ? { top: at.y + 18 } : { bottom: vh - at.y + 18 };
  const line = (path: string, n: number) => `${blobHref(repo, found?.head ?? "", path)}#L${n}`;
  return (
    <div
      ref={panel}
      tabIndex={-1}
      role="dialog"
      aria-label={`Where ${name} is defined and used`}
      className="pop pop-in fixed z-40 max-h-[50vh] max-w-[calc(100vw-16px)] overflow-y-auto rounded-lg py-2 text-[12.5px] outline-none motion-reduce:animate-none"
      style={{ left, width, ...place }}
    >
      <div className="flex items-center gap-2 px-3 pb-1.5">
        <span className="min-w-0 flex-1 truncate font-mono text-[12px] text-fg">{name}</span>
        <span className="shrink-0 text-[11px] text-subtle">on the default branch</span>
        <button type="button" onClick={onClose} aria-label="Close" className="grid size-5 place-items-center rounded text-subtle hover:bg-fg/[0.06] hover:text-fg">
          <X className="size-3.5" />
        </button>
      </div>
      {error ? (
        <p className={`px-3 py-1 ${error === INDEXING ? "text-subtle" : "text-danger"}`}>{error}</p>
      ) : !found ? (
        <div className="px-3 py-1 text-subtle">
          <Connecting shape="lines" rows={2} label="Looking it up…" />
        </div>
      ) : found.definitions.length === 0 && found.references.length === 0 ? (
        <p className="px-3 py-1 text-subtle">Not found on the default branch. Names under 3 characters and very common ones aren&apos;t indexed: code search finds those.</p>
      ) : (
        <>
          {found.definitions.length > 0 && (
            <Section title={`Defined in ${found.definitions.length}${found.definitions_truncated ? "+" : ""}`}>
              {found.definitions.map((d) => (
                <Link key={`${d.path}:${d.line}`} href={line(d.path, d.line)} onClick={onClose} className="flex items-center gap-2 px-3 py-1 hover:bg-fg/[0.06]">
                  <span className="min-w-0 flex-1 truncate font-mono text-[11.5px]">
                    {d.path}
                    <span className="text-subtle">:{d.line}</span>
                  </span>
                  <span className="shrink-0 text-[11px] text-subtle">{d.kind}</span>
                </Link>
              ))}
            </Section>
          )}
          {found.references.length > 0 && (
            <Section title={`Used in ${found.references.length}${found.references_truncated ? "+" : ""} file${found.references.length === 1 ? "" : "s"}`}>
              {found.references.map((r) => (
                <Link key={r.path} href={line(r.path, r.lines[0] ?? 1)} onClick={onClose} className="flex items-center gap-2 px-3 py-1 hover:bg-fg/[0.06]">
                  <span className="min-w-0 flex-1 truncate font-mono text-[11.5px]">{r.path}</span>
                  <span className="shrink-0 font-mono text-[11px] text-subtle tabular-nums">{r.count}</span>
                </Link>
              ))}
            </Section>
          )}
        </>
      )}
    </div>
  );
}

function Section({ title, children }: { title: string; children: ReactNode }) {
  return (
    <section className="border-t border-line pt-1.5 first-of-type:border-0">
      <h3 className="px-3 pb-0.5 text-[11px] font-medium text-subtle">{title}</h3>
      {children}
    </section>
  );
}

/** The identifier under a point in the page's text, or null. */
export function wordAt(x: number, y: number): string | null {
  const d = document as Document & { caretPositionFromPoint?: (x: number, y: number) => { offsetNode: Node; offset: number } | null };
  let node: Node | null = null;
  let off = 0;
  if (d.caretPositionFromPoint) {
    const p = d.caretPositionFromPoint(x, y);
    if (p) [node, off] = [p.offsetNode, p.offset];
  } else if (document.caretRangeFromPoint) {
    const r = document.caretRangeFromPoint(x, y);
    if (r) [node, off] = [r.startContainer, r.startOffset];
  }
  if (!node || node.nodeType !== Node.TEXT_NODE) return null;
  const t = node.textContent ?? "";
  let [a, b] = [off, off];
  // A name as the index reads one (ASCII letters, digits, `_` and `$`): a lookup of any other would
  // find nothing it stored.
  const part = /[\w$]/;
  while (a > 0 && part.test(t[a - 1])) a--;
  while (b < t.length && part.test(t[b])) b++;
  const w = t.slice(a, b);
  return /^[A-Za-z_$][\w$]{0,199}$/.test(w) ? w : null;
}
