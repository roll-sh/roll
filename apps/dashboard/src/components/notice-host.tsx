import { X } from "lucide-react";
import { useEffect } from "react";
import { drawsNotices, showNotice, useNotice } from "@/lib/notice";

/** The shell's one notice (`showNotice`): at the foot of the window, 5 s (7 for a failure), or until dismissed: always, for one that `stays`. */
export function NoticeHost() {
  const n = useNotice();
  useEffect(drawsNotices, []);
  useEffect(() => {
    if (!n || n.stays || n.busy) return;
    const t = setTimeout(() => showNotice(null), n.error ? 7000 : 5000);
    return () => clearTimeout(t);
  }, [n]);
  return (
    <div aria-live="polite" className="pointer-events-none fixed inset-x-0 bottom-5 z-[70] flex justify-center px-4 max-sm:bottom-4">
      {n && (
        <div
          key={n.key}
          data-busy={n.busy || undefined}
          role={n.error ? "alert" : "status"}
          style={{ ["--pop-from" as string]: "6px" }}
          className="pop pop-in pointer-events-auto flex max-w-[min(520px,100%)] items-center gap-2.5 rounded-xl py-2 pr-1.5 pl-3.5 text-[13px] data-busy:pr-3.5"
        >
          {n.error && <span aria-hidden className="size-1.5 shrink-0 rounded-full bg-danger" />}
          <span className={`min-w-0 flex-1 leading-snug wrap-anywhere ${n.busy ? "shimmer" : ""}`}>{n.text}</span>
          {n.action && (
            <button
              type="button"
              onClick={() => {
                n.action!.run();
                showNotice(null);
              }}
              className="h-7 shrink-0 rounded-md px-2 text-[12.5px] font-medium text-accent transition-colors hover:bg-fg/[0.06]"
            >
              {n.action.label}
            </button>
          )}
          {!n.busy && (
            <button type="button" onClick={() => showNotice(null)} aria-label="Dismiss" className="grid size-7 shrink-0 place-items-center rounded-md text-subtle transition-colors hover:bg-fg/[0.06] hover:text-fg">
              <X className="size-3.5" strokeWidth={1.5} />
            </button>
          )}
        </div>
      )}
    </div>
  );
}
