import { useReducedMotion } from "@roll/brand";
import { useEffect, useState } from "react";

/** What an agent is doing, a line at a time. With `goesOn`, the lines come round again and the last five stay. */
export function Log({ lines, gap, goesOn = false, className }: { lines: readonly string[]; gap: number; goesOn?: boolean; className: string }) {
  const calm = useReducedMotion();
  const [told, setTold] = useState(0);
  const n = calm ? lines.length : told;
  const next = calm ? null : n < lines.length ? gap : goesOn ? 2400 : null;
  useEffect(() => {
    if (next === null) return;
    const t = setTimeout(() => setTold((v) => v + 1), next);
    return () => clearTimeout(t);
  }, [n, next]);
  const from = Math.max(0, n - 5);
  return (
    <ul className={className}>
      {Array.from({ length: n - from }, (_, i) => {
        const line = lines[(from + i) % lines.length];
        return (
          <li key={from + i} data-cmd={line.startsWith("$ ") || undefined}>
            {line.replace(/^\$ /, "")}
          </li>
        );
      })}
    </ul>
  );
}
