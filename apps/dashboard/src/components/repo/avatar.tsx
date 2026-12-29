import type { CSSProperties } from "react";
import { blocksOf, blocksPath } from "@/lib/portrait";

/**
 * An owner's picture: their name as a solid block figure in its own colour (lib/portrait.ts), the
 * same for a name everywhere. A person's is round, its figure small enough
 * that the circle cuts no corner; an organisation's is a rounded square. With a
 * `className` the class sizes it (a portrait that grows with the screen). `color` is one somebody
 * picked instead of the name's.
 */
export function Portrait({ name, size = 40, org = false, color, className }: { name: string; size?: number; org?: boolean; color?: string; className?: string }) {
  const { cells, hue } = blocksOf(name);
  return (
    <span
      aria-hidden
      data-portrait={org ? "org" : "person"}
      className={`block shrink-0 overflow-hidden ${org ? "rounded-[24%]" : "rounded-full"} ${className ?? ""}`}
      style={{ "--who": color ?? `oklch(var(--lang-l) 0.15 ${hue})`, ...(className ? null : { width: size, height: size }) } as CSSProperties}
    >
      <svg viewBox={org ? "-1 -1 7 7" : "-1.2 -1.2 7.4 7.4"} className="block size-full" fill="currentColor">
        <path d={blocksPath(cells)} />
      </svg>
    </span>
  );
}
