import { useRouterState } from "@tanstack/react-router";
import { useEffect, useState } from "react";
import { useMarkBusy } from "./mark-state";

// What a navigation shows (components/loading.tsx has the rest). On its own because every page's
// first load has it, the public ones too, and the skeletons aren't for those.

/** Pending for longer than 150 ms: what the navigation indicators show. */
function useSlowNavigation() {
  const pending = useRouterState({ select: (s) => s.status === "pending" });
  const [slow, setSlow] = useState(false);
  useEffect(() => {
    if (!pending) {
      setSlow(false);
      return;
    }
    const t = setTimeout(() => setSlow(true), 150);
    return () => clearTimeout(t);
  }, [pending]);
  return slow;
}

/** The header's bottom edge while a navigation is slow: an accent sweep along the real border. */
export function NavProgress() {
  const slow = useSlowNavigation();
  return (
    <span aria-hidden data-shown={slow || undefined} className="nav-progress pointer-events-none absolute inset-x-0 -bottom-px h-px overflow-hidden">
      <i />
    </span>
  );
}

/** Mounted once at the root: the marks think while a navigation is pending. */
export function RouteBusy() {
  const pending = useRouterState({ select: (s) => s.status === "pending" });
  useMarkBusy(pending, 150);
  return null;
}
