import { bandPath, linePath } from "@/lib/curve";

const clamp = (n: number, max: number) => Math.min(max, Math.max(0, n));
/** The step under the pointer in `box`, of `n` spread edge to edge. */
export const stepAt = (x: number, box: DOMRect, n: number) => clamp(Math.round(((x - box.left) / box.width) * (n - 1)), n - 1);

/**
 * A row's days as a small curve, on the scale the rows share (`top`); `on` marks the day read. It ends
 * yesterday, and today is a ring: a day that isn't over is no fall. SVG that stretches with the page
 * (the strokes don't), so nothing is measured and the server draws it too.
 */
export function RowLine({ values, top, color, on }: { values: number[]; top: number; color: string; on: number | null }) {
  const last = values.length - 1;
  const y = values.map((v) => 100 - (v / top) * 100);
  const past = y.slice(0, last);
  return (
    <span aria-hidden data-line className="relative block h-7">
      <svg viewBox={`0 0 ${last} 100`} preserveAspectRatio="none" className="fade-in absolute inset-0 size-full overflow-visible">
        <path d={bandPath(past, past.map(() => 100))} fill={color} fillOpacity={0.16} />
        <path d={linePath(past)} fill="none" stroke={color} strokeWidth={1.5} strokeLinejoin="round" strokeLinecap="round" vectorEffect="non-scaling-stroke" />
      </svg>
      <i className="absolute left-full size-[7px] -translate-x-1/2 -translate-y-1/2 rounded-full border-[1.5px] bg-sheet" style={{ top: `${y[last]}%`, borderColor: color }} />
      {on !== null && (
        <>
          <i className="absolute -inset-y-2 w-px -translate-x-1/2 bg-fg/20" style={{ left: `${(on / last) * 100}%` }} />
          <i className="absolute size-2 -translate-x-1/2 -translate-y-1/2 rounded-full border-[1.5px] border-sheet" style={{ left: `${(on / last) * 100}%`, top: `${y[on]}%`, background: color }} />
        </>
      )}
    </span>
  );
}
