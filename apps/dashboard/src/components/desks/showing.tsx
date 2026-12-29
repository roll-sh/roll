import { useLocation } from "@tanstack/react-router";
import { useContext, useMemo, type ReactNode } from "react";
import { PageOf, useSpace, type DeskPage, type Of } from "@/lib/desks";
import { rowAt, rowsOf } from "@/lib/on-space";
import { ScopeOf, useOrgs } from "@/lib/org-scope";
import { Pictured } from "../shell-context";

/**
 * A page about everything: all in it shows whose it is on this space (docs/desks.md): the row of the sidebar that
 * its address names (`?of=`), or the first. One that's only drawn for its picture is the first.
 */
export function Showing({ page, children }: { page: DeskPage; children: ReactNode }) {
  const asked = useLocation({ select: (l) => (l.search as { of?: unknown } | undefined)?.of });
  const pictured = useContext(Pictured) !== null;
  const rows = rowsOf(useSpace(), page, useOrgs());
  return (
    <ShowsOf page={page} of={rowAt(rows, pictured ? undefined : asked)}>
      {children}
    </ShowsOf>
  );
}

export function ShowsOf({ page, of, children }: { page: DeskPage; of: Of; children: ReactNode }) {
  const outer = useContext(ScopeOf);
  return (
    <PageOf.Provider value={useMemo(() => ({ page, of }), [page, of])}>
      <ScopeOf.Provider value={of === "own" || of === "all" ? outer : of}>{children}</ScopeOf.Provider>
    </PageOf.Provider>
  );
}

/** What stands around a page is the space's, whatever the page shows. */
export const WholeSpace = ({ children }: { children: ReactNode }) => (
  <PageOf.Provider value={null}>
    <ScopeOf.Provider value={null}>{children}</ScopeOf.Provider>
  </PageOf.Provider>
);
