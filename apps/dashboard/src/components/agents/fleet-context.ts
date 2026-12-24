import { createContext, useContext } from "react";

/** A canvas of many machines (agents-canvas.tsx's `fleet`). */
export interface Fleet {
  /** It is one: a terminal is a short card until it's opened. */
  on: boolean;
  /** Every card in a machine's tile (docs/code/agents.md, "A fleet"), by canvas key: they draw themselves short. */
  tiled: ReadonlySet<string>;
}

export const NO_FLEET: Fleet = { on: false, tiled: new Set() };

export const FleetContext = createContext<Fleet>(NO_FLEET);

export const useTiled = (key: string) => useContext(FleetContext).tiled.has(key);
