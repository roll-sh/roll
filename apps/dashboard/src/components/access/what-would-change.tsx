import { useEffect, useState } from "react";
import { accessApi, simulationSummary, type Simulation, type SimulateChange } from "@/lib/access-api";
import { btn, ErrorNote } from "../ui";
import { relative } from "./shell";

/** At most this many changed requests are listed; the summary counts them all. */
const SHOWN = 12;

/**
 * "What would change": a proposed change (a token's new rules, a guardrail) replayed against the
 * last week's requests before it's saved (`POST /v1/access/simulate`, an admin's). It changes
 * nothing; an answer names requests by id, route and resource, never a value.
 */
export function WhatWouldChange({ change, disabled = false }: { change: SimulateChange; disabled?: boolean }) {
  const [sim, setSim] = useState<Simulation | null>(null);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  // An answer is about the change it was asked for: once that changes, it's gone.
  const key = JSON.stringify(change);
  useEffect(() => {
    setSim(null);
    setError(null);
  }, [key]);
  const look = async () => {
    setBusy(true);
    setError(null);
    try {
      setSim(await accessApi.simulate(change));
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setBusy(false);
    }
  };
  return (
    <div className="space-y-2 text-[12px]">
      {!sim ? (
        <button type="button" onClick={() => void look()} disabled={disabled || busy} className={btn}>
          {busy ? <span className="shimmer">Replaying the last week…</span> : "What would change"}
        </button>
      ) : (
        <div className="space-y-1.5 rounded-lg border border-line p-3">
          <p className="text-muted">{simulationSummary(sim)}</p>
          {sim.rows.length > 0 && (
            <ul className="space-y-1 font-mono text-[11px]">
              {sim.rows.slice(0, SHOWN).map((r) => (
                <li key={r.audit_id} className="flex flex-wrap gap-x-2 text-muted">
                  <span className="text-subtle">{relative(r.at)}</span>
                  <span>{r.grant ?? r.user}</span>
                  <span className="text-fg">
                    {r.route}
                    {r.resource ? ` ${r.resource}` : ""}
                  </span>
                  <span>
                    {r.was} → <span className={r.would_be === "may" ? "text-subtle" : r.would_be === "allow" ? "text-accent" : "text-fg"}>{r.would_be}</span>
                  </span>
                </li>
              ))}
            </ul>
          )}
          {sim.rows.length > SHOWN && <p className="text-subtle">and {sim.rows.length - SHOWN} more</p>}
        </div>
      )}
      <ErrorNote error={error} />
    </div>
  );
}
