/**
 * Copies of a sandbox (docs/code/agents.md, "Copies"): how many, and one click. They're named
 * after it, at its size; each is a sandbox of its own from then on.
 */

import { Minus, Plus } from "lucide-react";
import { useState } from "react";
import type { Machine } from "@/lib/agents-api";
import { closeProjectDialog } from "@/lib/agents-project-dialogs";
import { copyNames, formatRate, planLimitOf, type PlanLimit } from "@/lib/sandboxes-api";
import { btn, primary } from "../ui";
import { PlanLimitNote } from "./sandbox";
import { Dialog } from "./ui/dialog";
import { useAgents } from "./use-agents";

/** The most made at once. */
const MOST = 20;

const step = "grid size-9 place-items-center rounded-lg text-muted transition-colors duration-150 hover:bg-fg/[0.06] hover:text-fg disabled:opacity-30 disabled:hover:bg-transparent";

export function CopySandboxDialog({ machine, open, onExited }: { machine: Machine; open: boolean; onExited?: () => void }) {
  const { owner, services, sandboxes, client } = useAgents();
  const [count, setCount] = useState(1);
  const [made, setMade] = useState(0);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [limit, setLimit] = useState<PlanLimit | null>(null);
  const sb = sandboxes?.byMachine.get(machine.id);
  const list = sandboxes?.list;
  // Those being made count from the moment they're asked for.
  const room = !list || busy ? MOST : list.unlimited ? MOST : Math.max(0, list.max - list.sandboxes.length);
  const most = Math.min(MOST, room);
  const n = Math.min(count, Math.max(1, most));
  const names = copyNames(machine.name, n, [...client.data.machines.values()].map((m) => m.value.name));
  const rate = sb?.hourly?.running.price_usd ?? 0;

  const make = async () => {
    if (!services || !sb) return;
    setBusy(true);
    setError(null);
    setLimit(null);
    setMade(0);
    const look = machine.appearance;
    let done = 0;
    try {
      for (const name of names) {
        await services.sandboxes.create(owner, { name, copy_of: sb.id, ...(sb.project && { project: sb.project }), ...(look?.color && { color: look.color }), ...(look?.tags?.length && { tags: look.tags }) });
        setMade(++done);
      }
      closeProjectDialog();
    } catch (e) {
      setLimit(planLimitOf(e));
      const why = e instanceof Error ? e.message : String(e);
      setError(done ? `${done} of ${names.length} made. The next one wasn't: ${why}` : why);
      setCount(names.length - done);
    } finally {
      setBusy(false);
      sandboxes?.reload();
    }
  };

  return (
    <Dialog
      open={open}
      onExited={onExited}
      onClose={closeProjectDialog}
      busy={busy}
      title={`Copy ${machine.name}`}
      lead="Each copy starts with its files, tools, projects and keys. Running programs and conversations don't come along."
    >
      <form
        onSubmit={(e) => {
          e.preventDefault();
          void make();
        }}
      >
        <div className="flex items-center gap-3">
          <div className="flex shrink-0 items-center rounded-xl border border-line-2 p-0.5" role="group" aria-label="How many copies">
            <button type="button" className={step} aria-label="One fewer" disabled={busy || n <= 1} onClick={() => setCount(n - 1)}>
              <Minus className="size-3.5" strokeWidth={1.5} />
            </button>
            <input
              autoFocus
              aria-label="Copies"
              inputMode="numeric"
              value={n}
              disabled={busy}
              onFocus={(e) => e.currentTarget.select()}
              onChange={(e) => setCount(Math.max(1, Math.min(most || 1, Number(e.target.value.replace(/\D/g, "").slice(-2)) || 1)))}
              className="w-8 bg-transparent text-center font-mono text-[15px] tabular-nums outline-none"
            />
            <button type="button" className={step} aria-label="One more" disabled={busy || n >= most} onClick={() => setCount(n + 1)}>
              <Plus className="size-3.5" strokeWidth={1.5} />
            </button>
          </div>
          <div className="min-w-0 text-[12.5px]">
            <p className="truncate font-mono text-fg">{names.length > 2 ? `${names[0]} … ${names[names.length - 1]}` : names.join(", ")}</p>
            {rate > 0 && (
              <p className="mt-0.5 text-muted">
                <span className="font-mono">{formatRate(rate * n)}/h</span> while {n > 1 ? "they run" : "it runs"}
              </p>
            )}
          </div>
        </div>
        {room === 0 && <p className="mt-3 text-[12px] text-muted">You have {list!.max} sandboxes, as many as you can. Delete one first.</p>}
        {limit ? <div className="mt-3"><PlanLimitNote limit={limit} /></div> : error && <p role="alert" className="mt-3 text-[12px] text-danger">{error}</p>}
        <div className="mt-5 flex justify-end gap-2">
          <button type="button" className={btn} disabled={busy} onClick={closeProjectDialog}>
            Cancel
          </button>
          <button type="submit" className={primary} disabled={busy || room === 0 || !sb}>
            {busy ? <span className="shimmer">{names.length > 1 ? `Making ${Math.min(made + 1, names.length)} of ${names.length}…` : "Making it…"}</span> : n > 1 ? `Make ${n} copies` : "Make a copy"}
          </button>
        </div>
      </form>
    </Dialog>
  );
}
