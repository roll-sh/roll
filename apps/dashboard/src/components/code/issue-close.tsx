import { ChevronDown } from "lucide-react";
import { useState } from "react";
import { Menu, MenuItem, MenuPopup, MenuTrigger } from "../agents/ui/menu";
import { btn } from "../ui";
import { attempt } from "./edit-in-place";
import { StateIcon } from "./work-marks";

/**
 * Closing an issue the way it ended (GitHub's close reasons): completed (`done`), not planned
 * (`closed`), or a duplicate of another (`duplicate_of`, which closes it). A finished one reopens.
 */
export function IssueClose({ open, onState, onDuplicate }: { open: boolean; onState: (state: "open" | "done" | "closed") => Promise<unknown>; onDuplicate: (number: number) => Promise<unknown> }) {
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [dup, setDup] = useState<string | null>(null);
  const run = (fn: () => Promise<unknown>) => void attempt(fn, setBusy, setError);
  const n = Number(dup?.replace(/^#/, ""));
  const ok = Number.isSafeInteger(n) && n > 0;
  return (
    <span className="inline-flex flex-wrap items-center justify-end gap-2">
      {error && <span className="text-[12.5px] text-danger">{error}</span>}
      {!open ? (
        <button type="button" disabled={busy} className={`${btn} h-8`} onClick={() => run(() => onState("open"))}>
          Reopen
        </button>
      ) : dup !== null ? (
        <form
          className="inline-flex flex-wrap items-center gap-2"
          onSubmit={(e) => {
            e.preventDefault();
            if (ok) run(async () => (await onDuplicate(n), setDup(null)));
          }}
        >
          <input
            autoFocus
            value={dup}
            onChange={(e) => setDup(e.target.value)}
            onKeyDown={(e) => e.key === "Escape" && setDup(null)}
            placeholder="#12"
            aria-label="Duplicate of issue number"
            inputMode="numeric"
            className="h-8 w-20 rounded-lg border border-line-2 bg-transparent px-2.5 text-[13px] outline-none focus:border-line-3"
          />
          <button type="submit" disabled={busy || !ok} className={`${btn} h-8`}>
            Close as duplicate
          </button>
          <button type="button" onClick={() => setDup(null)} className="h-8 rounded-lg px-2 text-[12.5px] text-muted hover:text-fg">
            Cancel
          </button>
        </form>
      ) : (
        <Menu>
          <MenuTrigger disabled={busy} className={`${btn} h-8 outline-none`}>
            Close issue <ChevronDown className="-mr-0.5 size-3.5 text-subtle" />
          </MenuTrigger>
          <MenuPopup align="end">
            <MenuItem onClick={() => run(() => onState("done"))}>
              <StateIcon state="done" /> Completed
            </MenuItem>
            <MenuItem onClick={() => run(() => onState("closed"))}>
              <StateIcon state="closed" /> Not planned
            </MenuItem>
            <MenuItem onClick={() => setDup("")}>
              <StateIcon state="closed" /> Duplicate of…
            </MenuItem>
          </MenuPopup>
        </Menu>
      )}
    </span>
  );
}
