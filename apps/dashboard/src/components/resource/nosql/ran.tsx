import { useCallback, useLayoutEffect, useRef, useState } from "react";
import { History } from "lucide-react";
import { Popover, PopoverPopup, PopoverTrigger } from "@/components/agents/ui/popover";

/** What this browser ran here before, newest first, never with a password in it: `redact` takes those out. */
const KEPT = 100;
export function useHistory(key: string, redact: (text: string) => string) {
  const [all, set] = useState<readonly string[]>(() => {
    try {
      const h: unknown = JSON.parse(localStorage.getItem(key) ?? "[]");
      return Array.isArray(h) ? [...new Set(h.filter((x) => typeof x === "string").map(redact))].slice(0, KEPT) : [];
    } catch {
      return [];
    }
  });
  const remember = useCallback(
    (text: string) =>
      set((was) => {
        const said = redact(text.trim());
        if (!said) return was;
        const next = [said, ...was.filter((x) => x !== said)].slice(0, KEPT);
        try {
          localStorage.setItem(key, JSON.stringify(next));
        } catch {}
        return next;
      }),
    [key, redact],
  );
  return [all, remember] as const;
}

export const took = (ms: number) => (ms < 10 ? `${ms.toFixed(1)} ms` : ms < 1000 ? `${Math.round(ms)} ms` : ms < 120_000 ? `${(ms / 1000).toFixed(1)} s` : `${(ms / 60_000).toFixed(1)} min`);

/** Every row that's here, also those that aren't on screen. */
export function download(csv: string, name: string) {
  const url = URL.createObjectURL(new Blob([csv], { type: "text/csv" }));
  const a = document.createElement("a");
  a.href = url;
  a.download = `${name}-query.csv`;
  a.click();
  setTimeout(() => URL.revokeObjectURL(url), 1000);
}

/** How long it's been running, written without React. */
export function Clock({ from }: { from: number }) {
  const text = useRef<HTMLSpanElement>(null);
  // (Its end runs before the ref is cleared; an effect's comes after, with a tick in between.)
  useLayoutEffect(() => {
    const tell = () => (text.current!.textContent = ((performance.now() - from) / 1000).toFixed(1) + " s");
    tell();
    const id = setInterval(tell, 100);
    return () => clearInterval(id);
  }, [from]);
  return <span className="ns-clock" ref={text} aria-hidden />;
}

export const oneLine = (text: string) => text.replace(/\s+/g, " ").slice(0, 200);
/** What ran before. A click puts it in the editor and doesn't run it. */
export function Before({ all, put }: { all: readonly string[]; put: (text: string) => void }) {
  const [open, show] = useState(false);
  if (!all.length) return null;
  return (
    <Popover open={open} onOpenChange={show}>
      <PopoverTrigger className="rp-place" aria-label="Ran before" title="Ran before">
        <History />
      </PopoverTrigger>
      <PopoverPopup align="end" className="ns-pick ns-before">
        <div>
          <div role="list" aria-label="Ran before">
            {all.map((h) => (
              <button
                key={h}
                title={h}
                onClick={() => {
                  show(false);
                  put(h);
                }}
              >
                <span>{oneLine(h)}</span>
              </button>
            ))}
          </div>
        </div>
      </PopoverPopup>
    </Popover>
  );
}
