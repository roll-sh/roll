import { agoMs } from "@/lib/time";

/** The Secrets surface's controls, on the dashboard frame's tokens (docs/code/agents-design.md). */
export const button =
  "inline-flex h-7 shrink-0 items-center gap-1.5 rounded-md border border-line-2 bg-raised px-2.5 text-[12px] font-medium inset-shadow-highlight transition-[border-color,scale] duration-150 hover:border-line-3 active:scale-[0.97] disabled:pointer-events-none disabled:opacity-40 motion-reduce:transition-none";
export const primary =
  "inline-flex h-7 shrink-0 items-center gap-1.5 rounded-md bg-fg px-2.5 text-[12px] font-medium text-bg shadow-card inset-shadow-highlight transition-[opacity,scale] duration-150 hover:opacity-90 active:scale-[0.97] disabled:pointer-events-none disabled:opacity-40 motion-reduce:transition-none";
export const ghost =
  "inline-flex h-7 shrink-0 items-center gap-1.5 rounded-md px-2 text-[12px] text-muted transition-colors duration-150 hover:bg-fg/[0.05] hover:text-fg disabled:pointer-events-none disabled:opacity-40";
export const field =
  "h-8 w-full min-w-0 rounded-md border border-line-2 bg-panel-2 px-2.5 text-[12.5px] text-fg outline-none transition-colors placeholder:text-subtle focus:border-accent/60";
export const label = "mb-1 block text-[11px] font-medium text-subtle";

export const errorText = (e: unknown) => (e instanceof Error ? e.message : String(e));

/** Saves `text` as a file the browser downloads (an export). */
export function saveText(name: string, text: string, type = "text/plain") {
  const url = URL.createObjectURL(new Blob([text], { type }));
  const a = document.createElement("a");
  a.href = url;
  a.download = name;
  a.click();
  URL.revokeObjectURL(url);
}

/** An API error where it happened, never swallowed; dismissable when `onDismiss` is given. */
export function ErrorNote({ error, onDismiss, className = "" }: { error: string | null; onDismiss?: () => void; className?: string }) {
  if (!error) return null;
  return (
    <div role="alert" className={`fade-in flex items-start gap-2 rounded-lg border border-danger/40 bg-danger/[0.07] px-3 py-2 text-[12px] text-danger ${className}`}>
      <span className="min-w-0 flex-1 break-words">{error}</span>
      {onDismiss && (
        <button type="button" onClick={onDismiss} className="shrink-0 text-danger/70 hover:text-danger" aria-label="Dismiss">
          ×
        </button>
      )}
    </div>
  );
}

export function ago(ms: number, now = Date.now()) {
  return agoMs(ms, now);
}

/** A flat card for lists (`bg-panel`, hairline, the highlight). */
export const card = "rounded-xl border border-line-2 bg-panel inset-shadow-highlight";
