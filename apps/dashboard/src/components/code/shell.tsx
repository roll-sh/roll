import type { ReactNode } from "react";
import { AppShell } from "../app-shell";

/** The dashboard shell for roll code pages: they take the panel's whole width (sign-in is in every page's header). */
export function CodeShell({ crumb, actions, bleed, children }: { crumb: ReactNode; actions?: ReactNode; bleed?: boolean; children: ReactNode }) {
  return (
    <AppShell full crumb={crumb} bleed={bleed} actions={actions}>
      {children}
    </AppShell>
  );
}
