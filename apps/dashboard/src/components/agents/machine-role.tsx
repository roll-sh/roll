/**
 * A machine's role and lifetime where it shows (docs/code/agents.md, "Roles"): the role chip on its
 * card and rows, and a temporary machine's quiet countdown with one-click Keep. The editor is
 * `machine-role-editor.tsx` (the machine sheet and the new-sandbox popup).
 */

import { Hourglass } from "lucide-react";
import { useEffect, useState } from "react";
import type { Machine } from "@/lib/agents-api";
import { countdown, roleLabel } from "@/lib/machine-roles";
import { useAgents } from "./use-agents";

/** The role as a quiet chip: words, never a colour (the machine's colour is its tint). */
export function RoleChip({ machine, className = "" }: { machine: Pick<Machine, "appearance">; className?: string }) {
  const role = machine.appearance.role;
  if (!role) return null;
  return (
    <span data-role={role} className={`inline-flex max-w-28 shrink-0 items-center truncate rounded-[5px] border border-line-2 px-1.5 py-px text-[10.5px] leading-4 font-medium text-muted ${className}`} title={`Role: ${roleLabel(role)}`}>
      {roleLabel(role)}
    </span>
  );
}

/** A minute's tick while there's a countdown to show (and none under reduced motion is needed: it's text). */
function useMinute(on: boolean): number {
  const [now, setNow] = useState(() => Date.now());
  useEffect(() => {
    if (!on) return;
    const t = setInterval(() => setNow(Date.now()), 30_000);
    return () => clearInterval(t);
  }, [on]);
  return now;
}

/**
 * A temporary machine's countdown ("goes in 3 h", or what it waits on past its time) and Keep,
 * which takes its lifetime off in one click.
 */
export function LifetimeLine({ machine }: { machine: Machine }) {
  const { services, owner } = useAgents();
  const t = machine.temporary;
  const now = useMinute(!!t);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  if (!t) return null;
  const keep = async () => {
    if (!services) return;
    setBusy(true);
    setError(null);
    try {
      await services.machines.style(owner, machine.id, { temporary: null });
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setBusy(false);
    }
  };
  return (
    <div data-line data-lifetime className="flex items-center gap-1.5 text-[11.5px] text-subtle">
      <Hourglass className="size-3 shrink-0" strokeWidth={1.5} aria-hidden />
      <span className={`min-w-0 flex-1 truncate ${t.waiting ? "text-muted" : ""}`} title={new Date(t.expires_at).toLocaleString()}>
        {error ?? `Temporary · ${countdown(t, now)}`}
      </span>
      {services && (
        <button type="button" data-nodrag disabled={busy} onClick={keep} className="shrink-0 rounded px-1 text-[11.5px] font-medium text-muted transition-colors hover:text-fg disabled:opacity-50">
          Keep
        </button>
      )}
    </div>
  );
}
