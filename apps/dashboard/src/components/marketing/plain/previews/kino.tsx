import type { ReactNode } from "react";

/** The cinema these scenes are about: its website, its hall and its curtain. */
export const LIVE = "kino.up.roll.site";
export const PREVIEW = "kino-pv-3b9d.up.roll.site";

/** Widths and heights of the houses, left to right, in a town 1200 wide. */
const HOUSES: readonly (readonly [w: number, h: number])[] = [
  [70, 96], [48, 150], [84, 74], [36, 188], [66, 120], [92, 62], [44, 136], [58, 88], [74, 52], [40, 104], [88, 70], [52, 158], [62, 92], [34, 204], [78, 114], [56, 66], [46, 142], [90, 84], [82, 118],
];

/** The town at the giant's feet, with somebody still up in a window here and there. */
export function Town({ className = "" }: { className?: string }) {
  let x = 0;
  return (
    <svg aria-hidden viewBox="0 0 1200 210" preserveAspectRatio="xMidYMax slice" className={`pl-pv-town ${className}`}>
      {HOUSES.map(([w, h], i) => {
        const left = x;
        x += w;
        const lit: ReactNode[] = [];
        for (let wy = 210 - h + 14, r = 0; wy < 196; wy += 20, r++)
          for (let wx = left + 10, c = 0; wx < left + w - 12; wx += 15, c++) if ((i * 7 + r * 5 + c * 11) % 6 === 0) lit.push(<rect key={`${r}-${c}`} x={wx} y={wy} width={6} height={9} />);
        return (
          <g key={left}>
            <rect x={left} y={210 - h} width={w + 0.6} height={h} data-near={i % 2 || undefined} />
            <g className="pl-pv-lit">{lit}</g>
          </g>
        );
      })}
    </svg>
  );
}
