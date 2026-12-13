import { createContext, useContext, type ReactNode } from "react";

export interface CanvasProjects {
  /** Whether a project is pinned onto the view. */
  kept: (project: string) => boolean;
  /** Pin a project onto the view, or unpin it (absent: read-only, a share). */
  keep?: (project: string, on: boolean) => void;
}

/** No canvas here (the palette, the sidebar): nothing to pin. */
export const NO_CANVAS: CanvasProjects = { kept: () => false };
const Ctx = createContext<CanvasProjects>(NO_CANVAS);

export function CanvasProjectsProvider({ value, children }: { value: CanvasProjects; children: ReactNode }) {
  return <Ctx.Provider value={value}>{children}</Ctx.Provider>;
}

export const useCanvasProjects = () => useContext(Ctx);
