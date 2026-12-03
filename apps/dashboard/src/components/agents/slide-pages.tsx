/**
 * Pages that replace each other in one place (the ⌘K palette's views, the automations sheet's
 * stack): the new page slides 16px in from the side it comes from while the old one slides the
 * other way and fades, both over 200 ms; going deeper comes from the right, going back from the
 * left. The old page is taken out of the flow as it goes (motion's `popLayout`), so the new one is
 * where it ends up from the first frame, and it's inert. Each page is driven by `usePresenceTracks`,
 * so a quick back-and-forth turns the same page around. A change that keeps the page (a tab on the
 * same level) doesn't move it. Reduced motion: the new page at once. T3 remounts its palette views
 * with no motion (`CommandPalette.tsx`, keyed by the stack's depth); the slide is roll's.
 */

import { useReducedMotion } from "@roll/brand";
import { AnimatePresence, motion, usePresenceData, type Transition } from "motion/react";
import type { ReactNode, Ref } from "react";
import { EASE_OUT_SOFT, PANE_SWITCH } from "@/lib/agents-motion";
import { useEnteringValue, usePresenceTracks } from "./presence";

/** How far a page travels. */
const SHIFT = 16;
/** The page leaving: a touch quicker than the one arriving. */
const PAGE_OUT: Transition = { duration: 0.15, ease: EASE_OUT_SOFT };

/**
 * `direction`: 1 deeper, -1 back, 0 neither (a fade in place). `as="span"` inside phrasing content
 * (a dialog's title and lead). The parent is positioned: the page leaving is placed against it.
 */
export function SlidePages({ page, direction, className, as, children }: { page: string; direction: -1 | 0 | 1; className?: string; as?: "div" | "span"; children: ReactNode }) {
  return (
    <AnimatePresence mode="popLayout" initial={false} custom={direction}>
      <SlidePage key={page} className={className} as={as}>
        {children}
      </SlidePage>
    </AnimatePresence>
  );
}

function SlidePage({ className, as = "div", children, ref }: { className?: string; as?: "div" | "span"; children: ReactNode; ref?: Ref<HTMLDivElement> }) {
  const reduced = useReducedMotion();
  // The latest direction, for the page leaving too (its own props are frozen).
  const dir = (usePresenceData() as -1 | 0 | 1 | undefined) ?? 0;
  const x = useEnteringValue(SHIFT * dir, 0);
  const opacity = useEnteringValue(0, 1);
  const none: Transition = { duration: 0 };
  const present = usePresenceTracks(
    [
      { value: x, shown: 0, hidden: -SHIFT * dir, enter: reduced ? none : PANE_SWITCH, leave: reduced ? none : PAGE_OUT },
      { value: opacity, shown: 1, hidden: 0, enter: reduced ? none : PANE_SWITCH, leave: reduced ? none : PAGE_OUT },
    ],
    `${dir}|${reduced}`,
  );
  const Page = as === "span" ? motion.span : motion.div;
  return (
    <Page
      ref={ref}
      data-page={present ? "current" : "leaving"}
      data-from={present && dir !== 0 ? (dir > 0 ? "right" : "left") : undefined}
      inert={!present}
      aria-hidden={!present || undefined}
      className={className}
      style={{ x, opacity }}
    >
      {children}
    </Page>
  );
}
