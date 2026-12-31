/**
 * What the canvas folded and how to get at it (`foldQuiet` and `foldMachines` in
 * lib/agents-graph.ts): the fold cards (`folded-threads.tsx`, `folded-machines.tsx`) and the project cards (`nodes.tsx`) read it.
 */

import { createContext, useContext, type ReactNode } from "react";
import type { Fold } from "@/lib/agents-graph";

export interface CanvasFolds {
  /** Per container key (`p:…` in the overview, `g:…` inside a project), what it folded. */
  folded: ReadonlyMap<string, Fold>;
  /** The sandboxes with nothing on them, in one card (`foldMachines`). */
  machines?: readonly string[];
  /** Show a container's folded threads on the canvas, or fold them again. */
  toggle: (container: string) => void;
  /** Go into a project's space (absent: a read-only canvas). */
  drill?: (project: string) => void;
  /** The project whose space the canvas is, if it is one. */
  drilled?: string | null;
  /** Only this machine and what's on it. */
  enter?: (machine: string) => void;
  /** The machine the canvas is, if it is one. */
  entered?: string;
  /** Machines have no cards here: a project's card says which one it's on. */
  loose?: boolean;
}

const Ctx = createContext<CanvasFolds>({ folded: new Map(), toggle: () => {} });

export function CanvasFoldsProvider({ value, children }: { value: CanvasFolds; children: ReactNode }) {
  return <Ctx.Provider value={value}>{children}</Ctx.Provider>;
}

export const useCanvasFolds = () => useContext(Ctx);
