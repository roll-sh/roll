import { useCopy } from "../ui";
import { HorizonMark } from "@roll/brand";
import { Check, Copy, X } from "lucide-react";
import { useId, useRef, type ReactNode } from "react";
import { useModal } from "../use-modal";
import { SkeletonLines } from "../loading";
import { useMarkBusy } from "../mark-state";

// Same control styles as databases.tsx.
export const btn =
  "inline-flex items-center gap-1.5 rounded-lg border border-line px-2.5 py-1.5 text-[12px] text-muted transition hover:border-line-2 hover:text-fg disabled:opacity-40";
export const primary =
  "inline-flex shrink-0 items-center gap-1.5 rounded-lg bg-fg px-3 py-1.5 text-[13px] font-medium text-bg transition hover:opacity-85 disabled:opacity-50";
export const input =
  "rounded-lg border border-line bg-panel px-2.5 py-1.5 text-[13px] outline-none transition placeholder:text-subtle focus:border-line-2";
export const iconBtn =
  "rounded-md p-1.5 text-subtle transition hover:bg-panel-2 hover:text-fg disabled:opacity-40";
export const dangerLink = "inline-flex items-center gap-1.5 text-[12px] text-subtle transition hover:text-danger disabled:opacity-40";

export const ICON = { className: "size-3.5", strokeWidth: 1.5 } as const;

/** The shell's copy hook: "Copied" only once it was (the tasks key is shown once). */
export { useCopy };

// --- primitives ---

export function Panel({
  title,
  meta,
  actions,
  children,
  className = "",
}: {
  title?: ReactNode;
  meta?: ReactNode;
  actions?: ReactNode;
  children: ReactNode;
  className?: string;
}) {
  return (
    <section className={`flex min-w-0 flex-col rounded-2xl border border-line bg-panel ${className}`}>
      {(title || meta || actions) && (
        <div className="flex items-center justify-between gap-3 border-b border-line px-5 py-3.5">
          <h2 className="truncate text-[15px] font-medium">{title}</h2>
          <div className="flex shrink-0 items-center gap-2">
            {meta != null && meta !== false && <span className="text-[12px] text-subtle">{meta}</span>}
            {actions}
          </div>
        </div>
      )}
      {children}
    </section>
  );
}

export function Chip({ children, title, tone = "default" }: { children: ReactNode; title?: string; tone?: "default" | "accent" | "danger" }) {
  const cls =
    tone === "accent"
      ? "border-accent/30 text-accent"
      : tone === "danger"
        ? "border-danger/30 text-danger"
        : "border-line text-muted";
  return (
    <span title={title} className={`inline-flex max-w-full items-center gap-1 truncate rounded-md border px-1.5 py-px font-mono text-[11px] ${cls}`}>
      {children}
    </span>
  );
}

/** Small "label: value" pair for detail grids. */
export function Field({ label, children, mono = true }: { label: string; children: ReactNode; mono?: boolean }) {
  return (
    <div className="min-w-0">
      <p className="text-[11px] text-subtle">{label}</p>
      <div className={`mt-0.5 truncate text-[12px] ${mono ? "font-mono" : ""}`}>{children}</div>
    </div>
  );
}

export function CopyButton({ text, id, label }: { text: string; id?: string; label?: string }) {
  const { copied, copy } = useCopy();
  const k = id ?? text;
  return (
    <button onClick={() => copy(k, text)} className={iconBtn} title={label ?? "Copy"} type="button">
      {copied === k ? <Check {...ICON} className="size-3.5 text-ok" /> : <Copy {...ICON} />}
    </button>
  );
}

/** A panel's rows while they load (components/loading.tsx); `label` is what a screen reader hears. */
export function Loading({ label = "Loading…" }: { label?: string }) {
  useMarkBusy(true);
  return (
    <div aria-busy="true" className="skeleton-in px-5 py-4">
      <span className="sr-only" role="status">
        {label}
      </span>
      <SkeletonLines />
    </div>
  );
}

/** Segmented control for filters. */
export function Segmented<T extends string>({
  value,
  options,
  onChange,
}: {
  value: T;
  options: { value: T; label: string; count?: number }[];
  onChange: (v: T) => void;
}) {
  return (
    <div className="inline-flex flex-wrap rounded-lg border border-line p-0.5">
      {options.map((o) => (
        <button
          key={o.value}
          type="button"
          onClick={() => onChange(o.value)}
          className={`rounded-md px-2.5 py-1 text-[12px] transition ${
            o.value === value ? "bg-panel-2 text-fg" : "text-muted hover:text-fg"
          }`}
        >
          {o.label}
          {o.count != null && <span className="ml-1.5 font-mono text-[10px] text-subtle">{o.count}</span>}
        </button>
      ))}
    </div>
  );
}

/** Right-hand detail drawer, a modal dialog over the page (`useModal`): Escape or a click outside closes it. */
export function Drawer({ title, onClose, children, actions }: { title: ReactNode; onClose: () => void; children: ReactNode; actions?: ReactNode }) {
  const panel = useRef<HTMLElement>(null);
  const titleId = useId();
  useModal(panel, onClose);
  return (
    <div className="fixed inset-0 z-40 flex justify-end bg-(--scrim)" onMouseDown={(e) => e.target === e.currentTarget && onClose()}>
      <aside ref={panel} role="dialog" aria-modal="true" aria-labelledby={titleId} tabIndex={-1} className="drawer-in flex h-full w-full max-w-2xl flex-col border-l border-line bg-panel outline-none">
        <div className="flex h-14 shrink-0 items-center gap-3 border-b border-line px-5">
          <div id={titleId} className="min-w-0 flex-1 truncate text-[14px] font-medium">
            {title}
          </div>
          {actions}
          <button onClick={onClose} className={iconBtn} aria-label="Close">
            <X className="size-4" strokeWidth={1.5} />
          </button>
        </div>
        <div className="min-h-0 flex-1 overflow-y-auto">{children}</div>
      </aside>
    </div>
  );
}

export function Section({ title, children, aside }: { title: string; children: ReactNode; aside?: ReactNode }) {
  return (
    <div className="border-b border-line px-5 py-4 last:border-0">
      <div className="mb-2 flex items-center justify-between">
        <p className="text-[12px] text-subtle">{title}</p>
        {aside}
      </div>
      {children}
    </div>
  );
}

/** Busy indicator for icon buttons: the mark thinking at 14px. */
export function Spinner() {
  return <HorizonMark state="thinking" size={14} interactive={false} />;
}

/** "Load more" footer for cursor pagination. */
export function LoadMore({ cursor, onMore, loading }: { cursor: string | null | undefined; onMore: () => void; loading: boolean }) {
  if (!cursor) return null;
  return (
    <div className="border-t border-line px-5 py-3 text-center">
      <button onClick={onMore} disabled={loading} className={btn}>
        {loading ? <span className="shimmer">Loading…</span> : "Load more"}
      </button>
    </div>
  );
}
