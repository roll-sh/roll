/**
 * What making a pool on a new sandbox says, shared by the pool's settings (`pool.tsx`) and the
 * canvas's "+ Add" (`components/agents/pool-sandbox.tsx`): the terms line and the steps.
 */

import { Check } from "lucide-react";
import type { RentStep } from "@/lib/pool-host";

/** §6.3's one line, where the pool is made and where an account is added: small and plain. */
export const POOL_TERMS = "Pooled subscription sign-ins are outside the providers' terms (read 2026-12-06), and a provider can limit or close an account in the pool.";

/** The new sandbox's steps, in order, as the person reads them. */
const RENT_STEPS: { step: Exclude<RentStep["step"], "done">; words: string }[] = [
  { step: "renting", words: "Rent a sandbox" },
  { step: "starting", words: "Wait for it to start (about a minute)" },
  { step: "making", words: "Set the pool up on it" },
];

export function RentProgress({ at, failed }: { at: RentStep["step"]; failed: boolean }) {
  const reached = at === "done" ? RENT_STEPS.length : RENT_STEPS.findIndex((s) => s.step === at);
  return (
    <ol aria-label="Renting a sandbox for the pool" className="space-y-1.5 pt-1">
      {RENT_STEPS.map((s, i) => {
        const done = i < reached;
        const now = i === reached;
        return (
          <li key={s.step} className={`flex items-center gap-2 text-[12.5px] ${done ? "text-fg/85" : now ? (failed ? "text-danger" : "text-fg") : "text-subtle"}`} aria-current={now ? "step" : undefined}>
            <span aria-hidden className="grid size-3.5 place-items-center">
              {done ? <Check className="size-3.5 text-ok" strokeWidth={1.5} /> : <span className={`size-1.5 rounded-full ${now ? (failed ? "bg-danger" : "bg-accent") : "bg-subtle/60"}`} />}
            </span>
            {now && !failed ? <span className="shimmer">{s.words}…</span> : s.words}
          </li>
        );
      })}
    </ol>
  );
}
