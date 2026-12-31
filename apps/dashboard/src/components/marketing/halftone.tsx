import { useId } from "react";

const DOTS = { 25: [[0, 0]], 50: [[0, 0], [3, 3]], 75: [[0, 0], [3, 3], [3, 0]] } as const;

/**
 * The bento's halftone (`Dither` in art/kit.tsx) for anything that isn't a 320×200 drawing: it
 * fills its box with dots in the current colour, a quarter, half or three quarters of them on.
 * The dots never scale, so a bar is as crisp at any length.
 */
export function Halftone({ level = 50, className }: { level?: keyof typeof DOTS; className?: string }) {
  const id = useId().replace(/[^a-zA-Z0-9]/g, "");
  return (
    <svg aria-hidden className={`block size-full ${className ?? ""}`}>
      <defs>
        <pattern id={id} width={6} height={6} patternUnits="userSpaceOnUse">
          {DOTS[level].map(([x, y]) => (
            <rect key={`${x}${y}`} x={x} y={y} width={1.7} height={1.7} fill="currentColor" />
          ))}
        </pattern>
      </defs>
      <rect width="100%" height="100%" fill={`url(#${id})`} />
    </svg>
  );
}
