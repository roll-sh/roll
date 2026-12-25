import type { ReactNode } from "react";
import { KIND_HOME } from "@/lib/home-overview";
import type { ResourceKind } from "@/lib/workspace-api";
import { Link } from "../link";
import { openPalette } from "../palette";
import { opensPage } from "./page";

/**
 * Leads to all of one kind, as Home's "Resources" does: the only one there is opens (`only`, its address), and
 * several are listed on their page, or in ⌘K with that kind chosen once that page is gone.
 */
export function AllOf({ kind, only, className, children }: { kind: ResourceKind; only?: string; className?: string; children: ReactNode }) {
  const href = (opensPage(kind) && only) || KIND_HOME[kind];
  return href ? (
    <Link href={href} className={className}>
      {children}
    </Link>
  ) : (
    <button type="button" aria-haspopup="dialog" className={className} onClick={(e) => openPalette(e.currentTarget, kind)}>
      {children}
    </button>
  );
}
