import { Keyboard } from "lucide-react";
import { useRef } from "react";
import { useModal } from "../use-modal";

/** The repo keys, for the `?` sheet. */
const KEYS: [string[], string][] = [
  [["/"], "Search files and code"],
  [["t"], "The same"],
  [["⌘", "K"], "The same"],
  [["y"], "Pin the URL to this changeset (a permalink)"],
  [["l"], "Go to a line, on a file (or path:12 in the search)"],
  [["b"], "Blame, on a file"],
  [["⌘", "click"], "Where a name in a file is defined and used"],
  [["r"], "The same, for the name selected or a line number's names"],
  [["w"], "Wrap long lines, on a file"],
  [["↑", "↓"], "Move along a file's line numbers (shift selects)"],
  [["esc"], "Clear the selected lines"],
  [["?"], "These keys"],
];

/** `?`: the keys this page takes. */
export function KeysSheet({ onClose }: { onClose: () => void }) {
  const panel = useRef<HTMLDivElement>(null);
  useModal(panel, onClose);
  return (
    <div
      ref={panel}
      tabIndex={-1}
      role="dialog"
      aria-modal="true"
      aria-label="Keyboard shortcuts"
      className="fixed inset-0 z-50 flex items-start justify-center bg-(--scrim) px-4 pt-[14vh] outline-none backdrop-blur-sm"
      onMouseDown={(e) => e.target === e.currentTarget && onClose()}
    >
      <div className="pop rise w-full max-w-sm overflow-hidden rounded-xl">
        <div className="flex items-center gap-2.5 border-b border-line px-4 py-3">
          <Keyboard className="size-4 text-subtle" />
          <h2 className="text-[14px] font-medium">Keyboard shortcuts</h2>
          <button type="button" onClick={onClose} autoFocus className="ml-auto rounded border border-line px-1.5 font-mono text-[10px] text-subtle hover:text-fg">
            esc
          </button>
        </div>
        <ul className="py-1.5">
          {KEYS.map(([keys, what]) => (
            <li key={keys.join("") + what} className="flex items-center justify-between gap-4 px-4 py-1.5 text-[13px]">
              <span className="text-muted">{what}</span>
              <span className="flex gap-1">
                {keys.map((k) => (
                  <kbd key={k} className="min-w-5 rounded border border-line-2 bg-fg/[0.06] px-1.5 text-center font-mono text-[11px] text-fg">
                    {k}
                  </kbd>
                ))}
              </span>
            </li>
          ))}
        </ul>
      </div>
    </div>
  );
}
