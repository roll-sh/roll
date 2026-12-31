import type { Behaviour } from "@/lib/bot-motion";
import { useEffect, useState } from "react";
import type { Bot } from "../../bots";
import { BOTS } from "../../bots";
import { still } from "../../building/ticker";
import { Art, chance, EVERYBODY, Face, Goods, KIT, nth, pick, Seat, times, tint, useBeat } from "./kit";

/** How many came, hour by hour: always more towards the shop. */
const CAME = [46, 62, 54, 84, 78, 112, 104, 146, 170, 206];
const HOUR = 40;

/** The gelato shop is open. People keep coming, and the graph of them climbs. */
export function Apps({ on }: { on: boolean }) {
  const beat = useBeat(on, 850);
  return (
    <>
      <Art>
        {times(CAME.length + 1).map((i) => {
          const id = beat + i;
          const h = i ? CAME[i - 1] * (0.88 + chance(id) * 0.24) : 0;
          return <rect key={id} width="30" height="300" rx="3" className="hc-bar" data-now={i === CAME.length || undefined} style={{ transform: `translate(${(i - 1) * HOUR - 14}px, ${350 - h}px)` }} />;
        })}
      </Art>
      <Art>
        <g transform="translate(394 38) scale(1.56)">
          <path d="M72 46h28l-14 42z" className="al-cone" />
          <path d="M76 50l16 20M83 47l11 15M96 50L80 70M89 47L77 62" className="al-waffle" />
          <circle cx="86" cy="36" r="17" className="al-pink" />
          <circle cx="86" cy="17" r="14.500" className="al-mint" />
          <circle cx="86" cy="1" r="12" className="al-cream" />
          <rect x="16" y="98" width="140" height="112" className="al-5" />
          <rect x="28" y="106" width="116" height="58" className="hc-lit" />
        </g>
      </Art>
      <Seat x={490} y={214} size={78} bot={BOTS.bit} doing={on ? "done" : "idle"} />
      <Art>
        <g transform="translate(394 38) scale(1.56)">
          <rect x="18" y="162" width="136" height="9" className="al-1" />
          <text x="86" y="189" className="al-text al-mid" fontSize="16">gelato</text>
          {times(7).map((i) => <path key={i} d={`M${9 + i * 22} 84h22v22a11 11 0 0 1-22 0z`} className={i % 2 ? "al-2" : "al-1"} />)}
        </g>
      </Art>
      {/* The first in line goes in, and somebody else comes. */}
      {times(6).map((i) => {
        const who = pick(EVERYBODY.filter((b) => b !== BOTS.bit), beat + i);
        return <Seat key={beat + i} x={424 - i * 74} y={282} size={66} bot={who} doing={i > 1 ? "idle" : "done"} style={{ opacity: i % 5 ? 1 : 0 }} />;
      })}
    </>
  );
}

const ORDERS: readonly [who: string, what: string, price: string, is: string, color?: Bot["color"]][] = [
  ["Ada", "Yellow lamp", "$49", "lamp", "yellow"],
  ["Sam", "Two gelatos", "$9", "gelato"],
  ["Mia", "Film poster", "$18", "poster"],
  ["Leo", "Sunday loaf", "$7", "bread"],
  ["Noor", "Blue lamp", "$49", "lamp", "blue"],
  ["Kofi", "Film poster", "$18", "poster"],
  ["Iris", "Green lamp", "$49", "lamp", "green"],
  ["Tom", "Sunday loaf", "$7", "bread"],
  ["Lena", "One gelato", "$5", "gelato"],
];
const ROW = 50;

/** The shop's customers and what they bought. New orders land on top, and what a bot breaks is only its own copy. */
export function Postgres({ on }: { on: boolean }) {
  const beat = useBeat(on, 1150);
  return (
    <>
      <Seat x={176} y={136} size={80} bot={BOTS.rex} doing={on ? "running" : "idle"} />
      <Art>
        <g transform="translate(40 0) rotate(-3 150 300)">
          <rect x="60" y="206" width="190" height="190" rx="12" className="al-4" />
          <text x="78" y="235" className="al-text" fontSize="18">Rex’s copy</text>
          {times(4).map((i) => (
            <g key={i} transform={`translate(0 ${250 + i * 30})`}>
              <g className="hc-thrown" style={nth(i)}><rect x="78" width="154" height="22" rx="4" className="hc-slip" /><path d="M88 11h34M136 11h50M206 11h16" className="hc-scrawl" /></g>
            </g>
          ))}
        </g>
      </Art>
      <Art>
        <rect x="284" y="62" width="358" height="320" rx="14" className="al-1" />
        <clipPath id="hc-table"><rect x="285" y="63" width="356" height="318" rx="13" /></clipPath>
        <g clipPath="url(#hc-table)">
          {times(8).map((i) => {
            const id = beat - i;
            const [who, what, price, is, color] = pick(ORDERS, -id);
            return (
              <g key={id} className="hc-order" style={{ transform: `translateY(${62 + i * ROW}px)` }}>
                {/* The one that has just come in is lit for a moment. */}
                {id > 0 && <rect x="284" width="358" height={ROW} className="hc-new" />}
                <path d={`M284 ${ROW}h358`} className="hc-rule" />
                <text x="306" y="32" className="al-ink" fontSize="19">{who}</text>
                <g transform="translate(372 10) scale(.88)"><Goods is={is} color={color} /></g>
                <text x="416" y="32" className="al-ink hc-soft" fontSize="19">{what}</text>
                <text x="622" y="32" className="al-ink" fontSize="19" textAnchor="end">{price}</text>
              </g>
            );
          })}
        </g>
      </Art>
    </>
  );
}

/** Who's in which window, from the top left, and what they're at. */
const TENANTS: [number, Bot, Behaviour][] = [[0, BOTS.juno, "editing"], [2, BOTS.otto, "reading"], [4, BOTS.rex, "running"], [5, KIT, "writing"], [6, BOTS.clam, "editing"], [8, BOTS.bit, "searching"]];
const ROOM = { x: 52, y: 132, step: 77, floor: 78 };
const room = (i: number) => [ROOM.x + (i % 3) * ROOM.step, ROOM.y + Math.floor(i / 3) * ROOM.floor] as const;

/** The building with a bot at its laptop in most windows, day and night. One of them is done. */
export function Agents({ on }: { on: boolean }) {
  return (
    <>
      <Art>
        <rect x="36" y="118" width="255" height="260" className="al-5" />
        <rect x="26" y="106" width="275" height="14" className="al-2" />
        {times(9).map((i) => {
          const [x, y] = room(i);
          const tenant = TENANTS.find(([at]) => at === i)?.[1];
          return <rect key={i} x={x} y={y} width="69" height="66" className={tenant ? "hc-room" : "al-window"} style={tenant ? tint(tenant.color) : nth(i)} />;
        })}
      </Art>
      {TENANTS.map(([i, bot, doing]) => {
        const [x, y] = room(i);
        return <Seat key={i} x={x + 9} y={y + 6} size={51} bot={bot} doing={on && i === 4 ? "done" : doing} />;
      })}
      <Art>
        {TENANTS.map(([i]) => {
          const [x, y] = room(i);
          return <g key={i} transform={`translate(${x} ${y})`}><path d="M19 44h31l3 21H16z" className="al-1" /><circle cx="34.500" cy="54.500" r="2.500" className="hc-apple" /></g>;
        })}
        <g className="hc-says"><path d="M170 158h72a12 12 0 0 1 12 12v24a12 12 0 0 1-12 12h-58l-16 13v-49a12 12 0 0 1 2-12z" className="al-1" /><text x="211" y="189" className="al-ink al-mid" fontSize="21">Done!</text></g>
      </Art>
    </>
  );
}

const CREW = [BOTS.clam, BOTS.bit, BOTS.zed];
/** What a change looks like from afar: a few words long, each its own way. */
const words = (id: number) => { let x = 0; return times(4).map((i) => { const w = 24 + chance(id * 5 + i) * 58; const at = x; x += w + 14; return [at, w] as const; }); };

/** Three bots, one app: whatever each of them changes lands on the same pile. */
export function Code({ on }: { on: boolean }) {
  const beat = useBeat(on, 1000);
  return (
    <>
      {CREW.map((bot, i) => (
        <Seat key={bot.name} x={300 + i * 112} y={64} size={82} bot={bot} doing={on && beat % 3 === i ? "done" : "editing"} className={on && beat % 3 === i ? "hc-hop" : ""} />
      ))}
      <Art>
        {times(5).map((i) => {
          const id = beat - i;
          const bot = pick(CREW, id);
          return (
            <g key={id} className={id > 0 ? "hc-strip hc-landing" : "hc-strip"} style={{ transform: `translate(${(chance(id) - 0.5) * 26}px, ${146 + i * 38}px)` }}>
              <rect x="248" width="394" height="35" rx="7" className="al-1" />
              <path d="M255 0h34v35h-34a7 7 0 0 1-7-7V7a7 7 0 0 1 7-7z" style={{ fill: `var(--bot-${bot.color})`, opacity: 0.28 }} />
              <Face bot={bot} x={255} y={5} size={26} />
              {words(id).map(([x, w]) => <rect key={x} x={304 + x * 0.86} y="13" width={w * 0.86} height="9" rx="4.500" className="hc-word" />)}
            </g>
          );
        })}
        <rect x="196" y="260" width="520" height="130" rx="14" className="hc-slab" />
        <text x="226" y="326" className="al-ink" fontSize="58">your app</text>
      </Art>
    </>
  );
}

/** A number that goes up `by` some every moment, from `first` ms to `last` ms into the card's turn and after `again`. */
export function useCount(on: boolean, start: number, by: number, [last, again]: [number, number] = [Infinity, 0]) {
  const [n, setN] = useState(start);
  useEffect(() => {
    if (!on) return;
    if (still()) return setN((v) => v + by);
    const from = performance.now();
    const timer = setInterval(() => {
      const t = performance.now() - from;
      if (t < last || t > again) setN((v) => v + Math.round(by * (0.6 + Math.random() * 0.8)));
    }, 60);
    return () => clearInterval(timer);
  }, [on, by, last, again]);
  return n;
}
export const spelled = (n: number) => String(n).replace(/\B(?=(\d{3})+$)/g, ",");

/** It counts faster than you can read. Pull the plug, put it back, and it still knows where it was. */
export function Redis({ on }: { on: boolean }) {
  // Never more figures than the screen has room for.
  const n = 48213 + (useCount(on, 0, 27, [1300, 2700]) % 50000);
  return (
    <Art>
      <g className="hc-plug">
        <path d="M-340 330C-120 330-60 214 24 214" className="hc-cable" />
        <path d="M68 199h34v9H68zM68 220h34v9H68z" className="al-2" />
        <rect x="6" y="182" width="68" height="64" rx="15" className="al-4" />
        <path d="M22 192v44M33 192v44M44 192v44" className="al-line" />
      </g>
      <rect x="92" y="112" width="212" height="214" rx="26" className="al-1" />
      <rect x="110" y="130" width="176" height="146" rx="13" className="al-screen" />
      <g className="hc-screen">
        <text x="198" y="184" className="al-count al-mid hc-figures" fontSize="47">{spelled(n)}</text>
        {times(14).map((i) => <rect key={i} x={122 + i * 11.100} y="204" width="7.500" height="60" rx="1.500" className="hc-pulse" style={{ transform: `scaleY(${(0.24 + i * 0.026 + chance(((n / 40) | 0) + i) * 0.38).toFixed(3)})` }} />)}
      </g>
      <text x="198" y="307" className="al-ink al-mid" fontSize="21">visits</text>
    </Art>
  );
}
