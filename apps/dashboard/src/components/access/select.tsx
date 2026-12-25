import { ChevronDown } from "lucide-react";
import type { ComponentProps } from "react";

/**
 * A select with roll's arrow where the dashboard's styles don't reach: the pages that connect an
 * app or a command line. In the dashboard every select has one of its own (globals.css).
 */
export function Select({ className = "", within = "block", ...props }: ComponentProps<"select"> & { within?: string }) {
  return (
    <span className={`relative ${within}`}>
      <select {...props} className={`${className} appearance-none pr-8`} />
      <ChevronDown aria-hidden className="pointer-events-none absolute top-1/2 right-2.5 size-4 -translate-y-1/2 text-subtle [[data-agents]_&]:hidden" />
    </span>
  );
}
