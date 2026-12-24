import { languageShares } from "@/lib/code-api";
import { languageColor } from "@/lib/language-colors";

/** Languages by bytes: one bar, each language in its colour (lib/language-colors.ts), and a legend. */
export function Languages({ languages }: { languages: Record<string, number> }) {
  const all = languageShares(languages);
  if (!all.length) return null;
  const top = all.slice(0, 6);
  const rest = all.slice(6).reduce((s, l) => s + l.share, 0);
  const rows = rest > 0 ? [...top, { name: "Other", bytes: 0, share: rest }] : top;
  const shade = (name: string) => (name === "Other" ? "var(--viz-other)" : languageColor(name));
  return (
    <div>
      <div className="flex h-1.5 gap-px overflow-hidden rounded-full">
        {rows.map((l) => (
          <span key={l.name} style={{ width: `${l.share * 100}%`, background: shade(l.name) }} title={`${l.name} ${(l.share * 100).toFixed(1)}%`} />
        ))}
      </div>
      <ul className="mt-3 grid grid-cols-2 gap-x-3 gap-y-1.5 text-[12px]">
        {rows.map((l) => (
          <li key={l.name} className="flex min-w-0 items-center gap-1.5">
            <span className="size-2 shrink-0 rounded-full" style={{ background: shade(l.name) }} />
            <span title={l.name} className="truncate text-muted">{l.name}</span>
            <span className="ml-auto font-mono text-[11px] text-subtle tabular-nums">{(l.share * 100).toFixed(1)}%</span>
          </li>
        ))}
      </ul>
    </div>
  );
}

/** Merges per day as a calm static line; the last day carries the accent dot. `filled` is a chart rather than a hint: a stronger line and area, all in the text's colour. */
export function Sparkline({ values, width = 120, height = 28, label = "Merges per day, last 30 days", filled = false }: { values: number[]; width?: number; height?: number; label?: string; filled?: boolean }) {
  if (values.length < 2) return null;
  const max = Math.max(1, ...values);
  const step = width / (values.length - 1);
  const pts = values.map((v, i) => [i * step, height - 2 - (v / max) * (height - 4)] as const);
  const d = pts.map(([x, y], i) => `${i ? "L" : "M"}${x.toFixed(1)},${y.toFixed(1)}`).join("");
  const [lx, ly] = pts[pts.length - 1];
  return (
    <svg width={width} height={height} viewBox={`0 0 ${width} ${height}`} className="overflow-visible" aria-label={label} role="img">
      <path d={`${d}L${width},${height}L0,${height}Z`} fill="currentColor" opacity={filled ? 0.28 : 0.06} />
      <path d={d} fill="none" stroke="currentColor" strokeWidth={filled ? 1.75 : 1.25} strokeLinejoin="round" strokeLinecap="round" opacity={filled ? 1 : 0.7} />
      <circle cx={lx} cy={ly} r={2} className={filled ? "fill-current" : "fill-accent"} />
    </svg>
  );
}

