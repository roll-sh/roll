import { LayoutGrid, Maximize, Search } from "lucide-react";
import type { ComponentProps } from "react";

/** What stands on the canvas's last strip, in its footer. */
type Press = Omit<ComponentProps<"button">, "type" | "children" | "className">;
export const FindButton = (on: Press) => (
  <button type="button" {...on}>
    <Search size={15} strokeWidth={1.5} /> Find <kbd>/</kbd>
  </button>
);
export const TidyButton = (on: Press) => (
  <button type="button" className="pc-tidy" {...on}>
    <LayoutGrid size={14} strokeWidth={1.5} /> Tidy
  </button>
);
export const FitButton = (on: Press) => (
  <button type="button" aria-label="Fit" title="Show every card (0)" {...on}>
    <Maximize size={15} strokeWidth={1.5} />
  </button>
);
