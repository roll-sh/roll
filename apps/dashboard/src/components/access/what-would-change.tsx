import { useCallback, useEffect, useRef, useState } from "react";
import { accessApi, simulationSummary, type Simulation, type SimulateChange } from "@/lib/access-api";
import { btn, ErrorNote } from "../ui";
import { relative } from "./shell";

/** At most this many changed requests are listed; the summary counts them all. */
const SHOWN = 12;

/**
 * A what-if of `change` (`POST /v1/access/simulate`, an admin's): asked with `look`, or at once
 * with `auto`. An answer is about the change it was asked for: once that changes, it's gone.
 */
export function useSimulation(change: SimulateChange | null, auto = false) {
  const [sim, setSim] = useState<Simulation | null>(null);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const key = change ? JSON.stringify(change) : "";
  // An answer that arrives after the change moved on is dropped.
  const current = useRef(key);
  const look = useCallback(async () => {
    if (!key) return;
    setBusy(true);
    setError(null);
    try {
      const answer = await accessApi.simulate(JSON.parse(key) as SimulateChange);
      if (current.current === key) setSim(answer);
    } catch (e) {
      if (current.current === key) setError(e instanceof Error ? e.message : String(e));
    } finally {
      if (current.current === key) setBusy(false);
    }
  }, [key]);
  useEffect(() => {
    current.current = key;
    setSim(null);
    setError(null);
    setBusy(false);
    if (auto && key) void look();
  }, [key, auto, look]);
  return { sim, busy, error, look };
}

/** A what-if's answer: the summary, then the first requests whose decision would change. */
export function SimulationResult({ sim }: { sim: Simulation }) {
  return (
    <div className="space-y-1.5 rounded-lg border border-line p-3">
      <p className="text-muted">{simulationSummary(sim)}</p>
      {sim.rows.length > 0 && (
        <ul className="space-y-1 font-mono text-[11px]">
          {sim.rows.slice(0, SHOWN).map((r) => (
            <li key={r.audit_id} className="flex flex-wrap gap-x-2 text-muted">
              <span className="text-subtle">{relative(r.at)}</span>
              <span>{r.grant ?? r.user}</span>
              {/* A route and resource run longer than a phone's row: they wrap rather than run out. */}
              <span className="min-w-0 text-fg [overflow-wrap:anywhere]">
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
  );
}

/**
 * "What would change": a token's new rules replayed against the last week's requests before
 * they're saved. It changes nothing; an answer names requests by id, route and resource, never a
 * value. The policy's edits are replayed by the review every save goes through (`PolicyReview`).
 */
export function WhatWouldChange({ change, disabled = false }: { change: SimulateChange; disabled?: boolean }) {
  const { sim, busy, error, look } = useSimulation(change);
  return (
    <div className="space-y-2 text-[12px]">
      {!sim ? (
        <button type="button" onClick={() => void look()} disabled={disabled || busy} className={btn}>
          {busy ? <span className="shimmer">Replaying the last week…</span> : "What would change"}
        </button>
      ) : (
        <SimulationResult sim={sim} />
      )}
      <ErrorNote error={error} />
    </div>
  );
}
