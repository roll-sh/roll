import { Box, Check, Container, Copy, Cpu, ShipWheel, type LucideIcon } from "lucide-react";
import { useCallback, useEffect, useRef, useState } from "react";
import { useCopy } from "@/components/ui";
import { shortDigest, type Digest, type PackageKind, type Paged, type VersionKind } from "@/lib/packages-api";

const KIND_ICON: Record<PackageKind, LucideIcon> = { container: Container, helm: ShipWheel, wasm: Cpu, artifact: Box };

/** A package's kind as an icon: a container, a chart's helm, a module, or a plain artifact. */
export function KindIcon({ kind, className = "size-4" }: { kind: PackageKind | VersionKind; className?: string }) {
  const Icon = kind === "image" || kind === "index" ? Container : (KIND_ICON[kind as PackageKind] ?? Box);
  return <Icon className={`shrink-0 ${className}`} />;
}

/** A tag, as it's typed after the colon. */
export function TagChip({ tag, latest = false }: { tag: string; latest?: boolean }) {
  return (
    <span
      title={tag}
      className={`inline-block max-w-[16rem] truncate rounded-md border px-1.5 py-px align-middle font-mono text-[11.5px] ${latest ? "border-accent/40 bg-accent/10 text-accent" : "border-line bg-panel-2 text-fg"}`}
    >
      {tag}
    </span>
  );
}

/** A digest's first twelve hex, copied whole. In a column the copy mark shows on hover; `marked` keeps it in a sentence. */
export function DigestChip({ digest, marked = false }: { digest: Digest; marked?: boolean }) {
  const { copied, copy } = useCopy();
  return (
    <button
      type="button"
      onClick={() => copy("d", digest)}
      title={`Copy ${digest}`}
      aria-label={`Copy the digest ${shortDigest(digest)}`}
      className="group inline-flex items-center gap-1 rounded font-mono text-[12px] text-muted outline-none transition-colors duration-150 hover:text-fg focus-visible:ring-2 focus-visible:ring-accent/70"
    >
      {shortDigest(digest)}
      {copied ? <Check className="size-3.5 text-ok" /> : <Copy className={`size-3.5 transition-opacity duration-150 group-hover:opacity-100 group-focus-visible:opacity-100 ${marked ? "opacity-60" : "opacity-0"}`} />}
    </button>
  );
}

/** A command to run, in mono, with one button that copies it. Long ones scroll inside. */
export function Command({ command, label = "Copy the command" }: { command: string; label?: string }) {
  const { copied, copy } = useCopy();
  return (
    <div className="flex items-center gap-2 rounded-lg border border-line bg-bg py-1 pr-1 pl-3">
      <span aria-hidden className="font-mono text-[12.5px] text-subtle select-none">
        $
      </span>
      <code title={command} className="min-w-0 flex-1 truncate font-mono text-[12.5px] text-fg">
        {command}
      </code>
      <button
        type="button"
        onClick={() => copy("c", command)}
        aria-label={label}
        title={label}
        className="flex size-7 shrink-0 items-center justify-center rounded-md text-subtle outline-none transition-colors duration-150 hover:bg-fg/[0.06] hover:text-fg focus-visible:ring-2 focus-visible:ring-accent/70"
      >
        {copied ? <Check className="size-3.5 text-ok" /> : <Copy className="size-3.5" />}
      </button>
    </div>
  );
}

export interface Pages<T> {
  rows: T[] | null;
  error: string | null;
  /** There's a page after these. */
  more: boolean;
  /** The next page is on its way. */
  loading: boolean;
  showMore: () => void;
  /** Read from the top again (after a change). */
  reload: () => void;
}

/**
 * A paged list, read a page at a time: the first page whenever `key` changes, the next on
 * `showMore`. Follows the API's cursor, never a row count (a short page isn't the end). An answer
 * to a list the page has since left is dropped.
 */
export function usePages<T>(key: string, load: (after?: string) => Promise<Paged<T>>): Pages<T> {
  const [rows, setRows] = useState<T[] | null>(null);
  const [next, setNext] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [loading, setLoading] = useState(false);
  const [turn, setTurn] = useState(0);
  const current = useRef("");
  const loader = useRef(load);
  loader.current = load;

  useEffect(() => {
    const mine = `${key}#${turn}`;
    current.current = mine;
    setError(null);
    setLoading(true);
    loader.current().then(
      (p) => {
        if (current.current !== mine) return;
        setRows(p.page);
        setNext(p.next);
        setLoading(false);
      },
      (e: unknown) => {
        if (current.current !== mine) return;
        setError(e instanceof Error ? e.message : String(e));
        setLoading(false);
      },
    );
  }, [key, turn]);

  const showMore = useCallback(() => {
    if (!next || loading) return;
    const mine = current.current;
    setLoading(true);
    loader.current(next).then(
      (p) => {
        if (current.current !== mine) return;
        setRows((r) => [...(r ?? []), ...p.page]);
        setNext(p.next);
        setLoading(false);
      },
      (e: unknown) => {
        if (current.current !== mine) return;
        setError(e instanceof Error ? e.message : String(e));
        setLoading(false);
      },
    );
  }, [next, loading]);

  return { rows, error, more: next !== null, loading, showMore, reload: useCallback(() => setTurn((t) => t + 1), []) };
}

/** The list's last row: the next page, when there is one. */
export function ShowMore({ pages, what }: { pages: Pick<Pages<unknown>, "more" | "loading" | "showMore">; what: string }) {
  if (!pages.more) return null;
  return (
    <div className="mt-5 flex justify-center">
      <button
        type="button"
        onClick={pages.showMore}
        disabled={pages.loading}
        className="rounded-lg border border-line px-3.5 py-1.5 text-[13px] text-muted outline-none transition-colors duration-150 hover:border-line-2 hover:text-fg focus-visible:ring-2 focus-visible:ring-accent/70 disabled:opacity-60"
      >
        {pages.loading ? <span className="shimmer">Loading more {what}…</span> : `Show more ${what}`}
      </button>
    </div>
  );
}
