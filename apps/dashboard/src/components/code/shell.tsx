import { createContext, useContext, type ReactNode } from "react";
import { AppShell } from "../app-shell";

/**
 * Set by a public repo page that shows one of these pages inside its own frame (roll.sh's header,
 * the repo's tabs): then `CodeShell` is only the page's buttons above its content, and while the
 * page loads it shows `loading` (the page as read before) instead of a skeleton.
 */
export const InPublicFrame = createContext<{ loading?: ReactNode } | null>(null);

/** The dashboard shell for roll code pages: they take the panel's whole width (sign-in is in every page's header). */
export function CodeShell({ crumb, actions, bleed, children }: { crumb: ReactNode; actions?: ReactNode; bleed?: boolean; children: ReactNode }) {
  const framed = useContext(InPublicFrame);
  if (framed) {
    return (
      <div className="min-w-0">
        {actions && <div className="mb-6 flex flex-wrap items-center justify-end gap-2">{actions}</div>}
        {children}
      </div>
    );
  }
  return (
    <AppShell full crumb={crumb} bleed={bleed} actions={actions}>
      {children}
    </AppShell>
  );
}
