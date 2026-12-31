import type { ComponentProps, CSSProperties } from "react";
import type { CardKind } from "../../resource/page";
import { colourOf } from "../../resource/face";
import { arrow, type Line } from "./lines";

/** One connection as the canvas draws it (canvas.css, `.pc-edges`): faint, or in the colour of what it leads to while it's asked about. */
export function Wire({ line, to, look, wide, loose, bad, ...on }: { line: Line; to?: CardKind; look?: "hot" | "quiet"; wide?: number; loose?: boolean; bad?: boolean } & Omit<ComponentProps<"g">, "className" | "style">) {
  return (
    <g style={{ "--kind": to === "service" || !to ? "var(--soft)" : colourOf(to), "--wide": wide } as CSSProperties} className={look ? `pc-${look}` : ""} data-loose={loose || undefined} data-bad={bad || undefined} {...on}>
      <path className="pc-hit" d={line.d} />
      <path d={line.d} />
      <path className="pc-arrow" d={arrow(line)} />
    </g>
  );
}
