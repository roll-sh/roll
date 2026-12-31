import type { CSSProperties } from "react";
import type { Glyph } from "@/components/agents/brand-icons";
import type { State } from "./supply";

export const CELLS = 8;

/** A plan as a battery: its mark, and what's left of it. */
export function Battery({ Mark, name, left, state }: { Mark: Glyph; name: string; left: number; state: State }) {
  const full = Math.min(CELLS, Math.ceil(left * CELLS));
  return (
    <span className="pl-gw-battery" data-state={state} data-low={(full <= 2 && state === "used") || undefined}>
      <span><Mark aria-hidden /><b>{name}</b></span>
      <span aria-hidden>{Array.from({ length: CELLS }, (_, i) => <i key={i} data-on={CELLS - i <= full || undefined} style={{ "--i": CELLS - i } as CSSProperties} />)}</span>
    </span>
  );
}
