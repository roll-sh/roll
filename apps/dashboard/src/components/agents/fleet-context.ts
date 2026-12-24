import { createContext } from "react";

/** On a canvas of many machines (agents-canvas.tsx's `fleet`): a terminal is one short card until it's opened. */
export const FleetContext = createContext(false);
