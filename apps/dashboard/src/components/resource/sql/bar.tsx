import type { ReactNode } from "react";

/** A place's own row of controls: the branch first, whatever it is. */
export const Bar = ({ children }: { children: ReactNode }) => <div className="pg-bar">{children}</div>;
