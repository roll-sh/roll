import type { ReactNode } from "react";
import { Art, chance, Drift, EVERYBODY, Face, pick, times } from "./kit";

/**
 * What's behind each card's drawing, from edge to edge: the place it stands in, dim enough to stay there.
 * It lies on the drawing's own sheet (kit.tsx), and runs past it where a card can be wider.
 */

/** A house `w` wide with its feet at `y`. */
const House = ({ x, y, w, h, flat, seed }: { x: number; y: number; w: number; h: number; flat?: boolean; seed: number }) => (
  <g transform={`translate(${x} ${y - h})`}>
    <path d={flat ? `M0 0h${w}v${h}h${-w}z` : `M0 0L${w / 2} ${-w * 0.34}L${w} 0v${h}h${-w}z`} className="hc-b1" />
    {times(Math.floor((h - 14) / 40)).flatMap((r) => times(Math.floor((w - 8) / 32)).map((c) => (
      <rect key={`${r}-${c}`} x={(w - Math.floor((w - 8) / 32) * 32) / 2 + 7 + c * 32} y={16 + r * 40} width="18" height="22" className={chance(seed * 31 + r * 7 + c) > 0.6 ? "hc-b3" : "hc-b0"} />
    )))}
  </g>
);

const BEHIND: Record<string, () => ReactNode> = {
  // A street of other houses.
  apps: () => (
    <>
      <Drift by={620} from={-1} turns={4} seconds={26}>{() => [[0, 92, 150], [98, 120, 224, 1], [224, 84, 128], [314, 132, 190], [452, 76, 250, 1], [534, 80, 146]].map(([x, w, h, flat], i) => <House key={x} x={x} y={350} w={w} h={h} flat={!!flat} seed={i} />)}</Drift>
    </>
  ),
  // The drawers it would take.
  postgres: () => <>{times(6).flatMap((r) => times(9).map((c) => <g key={`${r}-${c}`} transform={`translate(${-244 + c * 112} ${-14 + r * 63})`}><rect width="104" height="55" rx="5" className="hc-b1" /><rect x="34" y="12" width="36" height="11" rx="2" className="hc-b3" /><rect x="40" y="33" width="24" height="7" rx="3.500" className="hc-b0" /></g>))}</>,
  // Other buildings, with other lights on.
  agents: () => (
    <>
      {times(12).map((i) => <circle key={i} cx={-50 + chance(i) * 427} cy={chance(i + 60) * 190} r={0.9 + chance(i + 9) * 1.1} className="hc-b4" />)}
      <Drift by={440} from={-1} turns={3} seconds={30}>{() => [[0, 84, 206], [90, 72, 282], [168, 104, 170], [278, 72, 248], [356, 78, 194]].map(([x, w, h], i) => <House key={x} x={x - 100} y={350} w={w} h={h} flat seed={i + 40} />)}</Drift>
    </>
  ),
  // The wall the app is built of.
  code: () => <>{times(9).flatMap((r) => times(10).map((c) => <rect key={`${r}-${c}`} x={-256 + c * 104 + (r % 2) * 52} y={-8 + r * 42} width="98" height="36" rx="3" className={chance(r * 17 + c) > 0.72 ? "hc-b2" : "hc-b1"} />))}</>,
  // Other counters on the same wall.
  redis: () => <>{times(4).flatMap((r) => times(4).map((c) => <g key={`${r}-${c}`} transform={`translate(${-90 + c * 128} ${-16 + r * 104})`}><rect width="114" height="90" rx="14" className="hc-b1" /><rect x="11" y="11" width="92" height="52" rx="7" className="hc-b0" />{times(8).map((b) => { const h = 8 + chance(r * 40 + c * 9 + b) * 30; return <rect key={b} x={19 + b * 9.700} y={56 - h} width="6" height={h} className="hc-b3" />; })}</g>))}</>,
  // More photos, on their shelves.
  storage: () => (
    <>
      {times(3).map((r) => <g key={r}>
        <rect x="-80" y={112 + r * 116} width="490" height="8" className="hc-b3" />
        {times(5).map((c) => { const k = Math.floor(chance(r * 23 + c) * 4); const x = -72 + c * 98 + chance(c + r) * 12; const y = 112 + r * 116; return (
          <g key={c} transform={`translate(${x} ${y})`}>
            {k === 0 && <><rect y="-84" width="68" height="84" className="hc-b2" /><path d="M8 -20V-76h52v56l-16-22-14 16-8-10z" className="hc-b0" /></>}
            {k === 1 && <><rect y="-62" width="82" height="62" className="hc-b2" /><circle cx="60" cy="-42" r="8" className="hc-b0" /><path d="M8-8l22-30 16 20 10-10 18 20z" className="hc-b0" /></>}
            {k === 2 && times(5).map((i) => <rect key={i} x={i * 14} y={-58 - chance(i + c) * 26} width="11" height={58 + chance(i + c) * 26} className={i % 2 ? "hc-b1" : "hc-b2"} />)}
            {k === 3 && <><path d="M0 0v-70h44l18 18v52z" className="hc-b2" /><path d="M12-40h36M12-28h36M12-16h22" className="hc-bl" /></>}
          </g>
        ); })}
      </g>)}
    </>
  ),
  // Other posters on the same wall.
  previews: () => <>{times(2).flatMap((r) => times(3).map((c) => <g key={`${r}-${c}`} transform={`translate(${-158 + c * 172} ${-94 + r * 226 + (c % 2) * 30}) rotate(${(chance(r * 6 + c) - 0.5) * 4})`}><rect width="150" height="204" className="hc-b1" />{pick([<circle key="0" cx="75" cy="92" r="46" className="hc-b3" />, <path key="1" d="M20 150L75 50l55 100z" className="hc-b3" />, <Face key="2" bot={pick(EVERYBODY, r * 3 + c)} x={32} y={46} size={86} dim />, <path key="3" d="M20 60h110v26H20zM20 98h80v26H20z" className="hc-b3" />], c + r * 3)}<path d="M18 182h64" className="hc-bl" strokeWidth="8" /></g>))}</>,
  // A shop full of lamps.
  search: () => (
    <>
      {times(3).map((r) => <g key={r}>
        <rect x="-190" y={78 + r * 126} width="870" height="8" className="hc-b3" />
        {times(10).map((c) => { const k = Math.floor(chance(r * 37 + c) * 4); return (
          <g key={c} transform={`translate(${-206 + c * 92} ${78 + r * 126})`}>
            {k === 0 && <path d="M18 0a16 7 0 0 1 32 0zM31-8h6v-40h-6zM18-96h32l16 48H2z" className="hc-b2" />}
            {k === 1 && <><circle cx="34" cy="-66" r="25" className="hc-b2" /><path d="M31 0h6v-44h-6zM16 0a18 6 0 0 1 36 0z" className="hc-b2" /></>}
            {k === 2 && <path d="M16 0c-14-22-8-44 8-52v-14h20v14c16 8 22 30 8 52z" className="hc-b1" />}
            {k === 3 && <path d="M6-52a28 28 0 0 1 56 0zM31 0h6v-52h-6zM16 0a18 6 0 0 1 36 0z" className="hc-b2" />}
          </g>
        ); })}
      </g>)}
    </>
  ),
  // A shelf of spare ones.
  gateway: () => <>{times(3).flatMap((r) => times(11).map((c) => { const left = Math.floor(chance(r * 19 + c) * 5); return <g key={`${r}-${c}`} transform={`translate(${-186 + c * 84} ${-30 + r * 142})`}><rect x="22" y="-8" width="24" height="12" rx="4" className="hc-b1" /><rect width="68" height="118" rx="13" className="hc-b1" />{times(4).map((b) => <rect key={b} x="10" y={14 + b * 24} width="48" height="16" rx="3" className={b >= 4 - left ? "hc-b3" : "hc-b0"} />)}</g>; }))}</>,
  // The village asleep.
  tasks: () => (
    <>
      {times(18).map((i) => <path key={i} d="M0-3.500L1 -1 3.500 0 1 1 0 3.500-1 1-3.500 0-1-1z" transform={`translate(${-50 + chance(i) * 427} ${chance(i + 90) * 230}) scale(${0.6 + chance(i + 5) * 0.8})`} className="hc-b4" />)}
      <Drift by={420} from={-1} turns={3} seconds={40}>{() => [[0, 66, 92], [74, 88, 60], [170, 56, 116], [234, 96, 74], [338, 72, 98]].map(([x, w, h], i) => <House key={x} x={x} y={330} w={w} h={h + 30} seed={i + 70} />)}</Drift>
    </>
  ),
  // Keys on their hooks.
  secrets: () => <>{times(3).flatMap((r) => times(6).map((c) => <g key={`${r}-${c}`} transform={`translate(${-32 + c * 76} ${14 + r * 124})`}><rect x="-26" y="-4" width="64" height="112" rx="6" className="hc-b1" /><circle cx="6" cy="6" r="3.500" className="hc-b4" />{chance(r * 13 + c) > 0.2 && <g className="hc-hang" style={{ transformOrigin: "6px 6px", animationDelay: `${-chance(c + r) * 2}s` }}><path d="M6 8a16 16 0 0 1 5 31v44H-1V72h-9v-9h9V39A16 16 0 0 1 6 8zM6 16a8 8 0 1 0 0 16a8 8 0 1 0 0-16z" fillRule="evenodd" className="hc-b3" /></g>}</g>))}</>,
  // The racks it comes from.
  queues: () => (
    <>
      {times(3).map((r) => <rect key={r} x="-80" y={96 + r * 104} width="490" height="7" className="hc-b3" />)}
      {times(2).map((c) => <rect key={c} x={58 + c * 156} y="-10" width="7" height="370" className="hc-b2" />)}
      {times(3).flatMap((r) => times(6).map((c) => { const w = 40 + chance(r * 15 + c) * 26; const h = 34 + chance(r * 11 + c + 5) * 40; return chance(r * 3 + c * 5) > 0.14 && <g key={`${r}-${c}`} transform={`translate(${-88 + c * 78} ${96 + r * 104 - h})`}><rect width={w} height={h} className="hc-b2" /><rect x={w / 2 - 6} width="12" height="10" className="hc-b0" /></g>; }))}
    </>
  ),
  // Everybody who's listening.
  streams: () => <>{times(5).flatMap((r) => times(6).map((c) => <g key={`${r}-${c}`} className="hc-nod" style={{ animationDelay: `${-chance(r * 13 + c) * 1.6}s` }}><Face bot={pick(EVERYBODY, r * 3 + c * 5)} x={-64 + c * 76 + (r % 2) * 38} y={-6 + r * 74} size={58} dim /></g>))}</>,
  // Rows to the horizon.
  nosql: () => <>{times(11).flatMap((r) => { const y0 = 178 + (1.21 ** r - 1) * 34; const y1 = 178 + (1.21 ** (r + 0.8) - 1) * 34; const k0 = 0.4 + (y0 - 178) / 120; const k1 = 0.4 + (y1 - 178) / 120; return times(12).map((c) => { const a = (c - 6) * 74 + 4; const b = a + 66; return <path key={`${r}-${c}`} d={`M${(163.5 + a * k0).toFixed(1)} ${y0.toFixed(1)}L${(163.5 + b * k0).toFixed(1)} ${y0.toFixed(1)}L${(163.5 + b * k1).toFixed(1)} ${y1.toFixed(1)}L${(163.5 + a * k1).toFixed(1)} ${y1.toFixed(1)}z`} className={`hc-tile ${chance(r * 12 + c) > 0.62 ? "hc-b3" : "hc-b2"}`} style={{ animationDelay: `${r * 0.09}s` }} />; }); })}</>,
  // More doors down the hall.
  access: () => (
    <>
      <path d="M-420 92h1160v6H-420z" className="hc-b3" />
      {times(9).filter((c) => c < 4 || c > 6).map((c) => <g key={c} transform={`translate(${-388 + c * 101} 112)`}><rect width="92" height="260" className="hc-b1" /><path d="M14 16h64v84H14zM14 118h64v120H14z" className="hc-bs" /><circle cx="79" cy="130" r="5" className="hc-b3" /></g>)}
      {times(5).map((c) => <g key={c} transform={`translate(${-240 + c * 202} 0)`}><path d="M-1.500 0h3v30h-3zM-20 52a20 22 0 0 1 40 0z" className="hc-b3" /><path d="M-20 54h40l26 38h-92z" className="hc-b1" /></g>)}
    </>
  ),
};

export const Back = ({ slug }: { slug: string }) => <Art className="hc-back">{BEHIND[slug]()}</Art>;
