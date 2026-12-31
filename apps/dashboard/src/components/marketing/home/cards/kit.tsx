import { createContext, useContext, useEffect, useRef, useState, type CSSProperties, type ReactNode } from "react";
import type { BotColor } from "@/lib/bot-color";
import { botFace } from "@/lib/bot-face";
import { hexPath } from "@/lib/bot-hex";
import type { Behaviour } from "@/lib/bot-motion";
import { BOTS, type Bot } from "../../bots";
import { LiveBot } from "../../building/live-bot";
import { fillOf, inkOf } from "../../building/palette";
import { play, still } from "../../building/ticker";

/**
 * What the cards' pictures are drawn with. A picture is a sheet of its own units (`Sheet`), which stands
 * on its card's bottom edge and is wider than nothing: whatever is drawn outside of it still shows, as far
 * as the card goes. So the same drawing fills a card of any width.
 */
type Size = readonly [w: number, h: number];
/** A card of one column, and one of two. */
export const ONE: Size = [327, 350];
export const WIDE: Size = [666, 350];
export const Sheet = createContext<Size>(ONE);

export function Art({ className = "", children }: { className?: string; children: ReactNode }) {
  const [w, h] = useContext(Sheet);
  return <svg viewBox={`0 0 ${w} ${h}`} className={`hc-art ${className}`}>{children}</svg>;
}

export const times = (n: number) => Array.from({ length: n }, (_, i) => i);
export const nth = (n: number) => ({ "--n": n }) as CSSProperties;
/** Always the same number from 0 to 1 for the same `i`, on the server too. */
export const chance = (i: number) => {
  let n = Math.imul((i + 11) ^ ((i + 11) >>> 7), 2654435761);
  n = Math.imul(n ^ (n >>> 15), 2246822519);
  return ((n ^ (n >>> 13)) >>> 8) / 2 ** 24;
};
const wrap = (i: number, n: number) => ((i % n) + n) % n;
export const pick = <T,>(list: readonly T[], i: number) => list[wrap(i, list.length)];

/** Goes up by one when `on` starts, and every `every` ms while it lasts. It never goes back, so nothing is undone when a card's turn is over. */
export function useBeat(on: boolean, every: number) {
  const [beat, setBeat] = useState(0);
  useEffect(() => {
    if (!on) return;
    setBeat((n) => n + 1);
    if (still()) return;
    const timer = setInterval(() => setBeat((n) => n + 1), every);
    return () => clearInterval(timer);
  }, [on, every]);
  return beat;
}

export const PIP: Bot = { name: "Pip", seed: "shape_sprout_dot", color: "teal" };
export const KIT: Bot = { name: "Kit", seed: "shape_lynx_dot", color: "blue" };
export const NOVA: Bot = { name: "Nova", seed: "shape_screen_dot", color: "violet" };
export const EVERYBODY: readonly Bot[] = [BOTS.juno, BOTS.otto, BOTS.rex, BOTS.zed, BOTS.clam, BOTS.bit, PIP, KIT];

/** A bot's face, still. In its own colour, or `dim`: one of a crowd. */
export function Face({ bot, x, y, size, shut, dim }: { bot: Bot; x: number; y: number; size: number; shut?: boolean; dim?: boolean }) {
  const { design, eyes } = botFace(`bot:${bot.seed}`, 100);
  return (
    <g transform={`translate(${x} ${y}) scale(${size / 100})`} style={{ fill: dim ? "var(--hc-face)" : fillOf(bot.color) }}>
      {design.body && <path d={design.body} />}
      <path d={hexPath(100, design.profile)} />
      <g style={{ fill: dim ? "var(--hc-eyes)" : inkOf(bot.color) }}>
        {eyes.map((e) => {
          const h = shut ? 3 : e.h * 100;
          return <rect key={e.x} x={e.x * 100} y={(e.y + e.h / 2) * 100 - h / 2} width={e.w * 100} height={h} rx={Math.min(e.w * 50, h / 2)} />;
        })}
      </g>
    </g>
  );
}

/** A living bot: `x` and `y` are its top left corner on the sheet. Its still face stands in until the living one is drawn. */
export function Seat({ x, y, size, bot, doing, className = "", style }: { x: number; y: number; size: number; bot: Bot; doing?: Behaviour; className?: string; style?: CSSProperties }) {
  const [w, h] = useContext(Sheet);
  const at = useRef<HTMLSpanElement>(null);
  const [alive, setAlive] = useState(false);
  useEffect(() => {
    if (!at.current) return;
    const stop = play(at.current, () => {
      setAlive(true);
      stop();
    });
    return stop;
  }, []);
  return (
    <span ref={at} className={`hc-seat ${className}`} style={{ left: `${(x / w) * 100}%`, top: `${(y / h) * 100}%`, width: `${(size / w) * 100}%`, ...style }}>
      <svg viewBox="0 0 100 100" className="hc-still" data-off={alive || undefined}><Face bot={bot} x={0} y={0} size={100} shut={doing === "asleep"} /></svg>
      <LiveBot seed={bot.seed} color={bot.color} doing={doing} />
    </span>
  );
}

/** What's behind repeats every `by` units, and goes that way slowly while the card has its turn. */
export function Drift({ by, from, turns, seconds, children }: { by: number; from: number; turns: number; seconds: number; children: () => ReactNode }) {
  return (
    <g className="hc-drift" style={{ "--by": `${-by}px`, animationDuration: `${seconds}s` } as CSSProperties}>
      {times(turns).map((i) => <g key={i} transform={`translate(${(from + i) * by} 0)`}>{children()}</g>)}
    </g>
  );
}

export const tint = (color: BotColor) => ({ "--bot": `var(--bot-${color})` }) as CSSProperties;

/** Things people buy, 34 by 34 with their feet at the bottom. */
export const Goods = ({ is, color = "yellow" }: { is: string; color?: BotColor }) => {
  switch (is) {
    case "lamp":
      return <g style={tint(color)}><path d="M9 33h16M17 33V14" className="hc-tint-line" /><path d="M10 3h14l5 14H5z" className="hc-tint" /></g>;
    case "gelato":
      return <g><path d="M10 17h14l-7 16z" fill="#dba765" /><circle cx="17" cy="14" r="8" className="al-pink-flat" /><circle cx="17" cy="6" r="6" fill="#a9d8b0" /></g>;
    case "poster":
      return <g style={tint("red")}><path d="M6 1h22v32H6z" className="hc-tint" /><circle cx="17" cy="14" r="6" fill="#f6e6bd" /><path d="M11 26h12" stroke="#f6e6bd" strokeWidth="2.500" /></g>;
    default:
      return <g><path d="M3 26c0-12 6-17 14-17s14 5 14 17q0 5-5 5H8q-5 0-5-5z" fill="#d19a55" /><path d="M11 12l3 8M18 11l3 8" stroke="#f6e6bd" strokeWidth="2.500" strokeLinecap="round" /></g>;
  }
};
