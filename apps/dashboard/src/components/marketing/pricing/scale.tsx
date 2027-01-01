import { useEffect, useRef, type CSSProperties } from "react";
import { PLANS } from "@/lib/plans";
import { money, type Month } from "@/lib/pricing";
import { BOTS, type Bot } from "../bots";
import { LiveBot } from "../building/live-bot";
import { clamp, paint, play, still } from "../building/ticker";

/** The dial goes three quarters round, a quarter of that for each plan's price to the next one's. */
const SWEEP = 270;
const STOPS = [...PLANS.map((p) => p.usd), 2_000];
const TICKS = 10;
/** Where a month's bill is on the dial, in degrees from the top. */
export function turnOf(usd: number) {
  const i = clamp(STOPS.findIndex((s) => usd < s) - 1, 0, STOPS.length - 2);
  const at = usd >= STOPS[STOPS.length - 1] ? STOPS.length - 1 : i + (usd - STOPS[i]) / (STOPS[i + 1] - STOPS[i]);
  return (at / (STOPS.length - 1) - 0.5) * SWEEP;
}
/** How far down the pan goes, in px, for what's used at list price. */
const dipOf = (usd: number) => clamp(Math.log10(1 + usd) * 17, 0, 46);

const CREW: readonly Bot[] = [BOTS.otto, BOTS.juno, BOTS.rex, BOTS.bit, BOTS.zed, BOTS.clam];
/** Heads that fit on the pan; the rest are a number. */
const SEATS = 6;

const at = (deg: number, r: number) => {
  const a = ((deg - 90) * Math.PI) / 180;
  return [160 + r * Math.cos(a), 160 + r * Math.sin(a)].map((v) => Math.round(v * 100) / 100) as [number, number];
};
const line = (deg: number, from: number, to: number) => {
  const [x1, y1] = at(deg, from);
  const [x2, y2] = at(deg, to);
  return { x1, y1, x2, y2 };
};

function Dial() {
  return (
    <svg viewBox="0 0 320 320" aria-hidden className="ps-dial">
      <circle cx="160" cy="160" r="156" className="ps-case" />
      <circle cx="160" cy="160" r="145" className="ps-face" />
      {STOPS.map((usd, i) => {
        const from = turnOf(usd);
        const [x, y] = at(from, usd < 500 ? 103 : 96);
        return (
          <g key={usd}>
            {i < STOPS.length - 1 && Array.from({ length: TICKS - 1 }, (_, k) => <line key={k} {...line(from + ((k + 1) * SWEEP) / (STOPS.length - 1) / TICKS, k === 4 ? 128 : 132, 138)} className="ps-tick" />)}
            <line {...line(from, 122, 138)} className="ps-stop" />
            <text x={x} y={y - 3} className="ps-at">{money(usd)}</text>
            {PLANS[i] && <text x={x} y={y + 11} className="ps-of">{PLANS[i].name}</text>}
          </g>
        );
      })}
      <g className="ps-needle">
        {/* Short of the numbers, so it never hides one, with a mark at the rim for where it points. */}
        <path d="M157 178 158.6 92h2.8L163 178zM152.5 7h15L160 20z" />
        <circle cx="160" cy="160" r="7" />
      </g>
    </svg>
  );
}

const Website = ({ asleep }: { asleep: boolean }) => (
  <svg viewBox="0 0 132 92" className="ps-site" data-asleep={asleep || undefined}>
    <rect x="1" y="1" width="130" height="90" rx="9" className="ps-box" />
    <path d="M1 20h130" className="ps-edge" />
    <circle cx="12" cy="10.5" r="2.5" /><circle cx="21" cy="10.5" r="2.5" /><circle cx="30" cy="10.5" r="2.5" />
    <g className="ps-content">
      <rect x="14" y="32" width="56" height="9" rx="2" />
      <rect x="14" y="47" width="42" height="5" rx="2" className="ps-dim" />
      <rect x="14" y="56" width="48" height="5" rx="2" className="ps-dim" />
      <rect x="14" y="69" width="26" height="11" rx="5.5" className="ps-go" />
      <rect x="82" y="32" width="36" height="48" rx="4" className="ps-dim" />
    </g>
  </svg>
);

const Checks = () => (
  <svg viewBox="0 0 84 92" className="ps-checks">
    {[0, 1, 2].map((i) => (
      <g key={i} transform={`translate(0 ${i * 31})`}>
        <rect x="1" y="1" width="82" height="27" rx="6" className="ps-box" />
        <path d="m12 15 4.5 4.5 8-9" className="ps-check" />
        <rect x="36" y="12" width={[34, 26, 30][i]} height="5" rx="2" className="ps-dim" />
      </g>
    ))}
  </svg>
);

/**
 * A shop's scale with the month on it. The needle is at the bill and the pan goes down with what's used. `awake` says which
 * of the bots are at work now, `web` whether the website is up. What's on it is said in words beside it.
 */
export function Scale({ month, usd, used, awake, web }: { month: Month; usd: number; used: number; awake: (i: number) => boolean; web: boolean }) {
  const el = useRef<HTMLDivElement>(null);
  const goal = useRef({ turn: turnOf(usd), dip: dipOf(used) });
  const first = useRef({ "--turn": `${turnOf(usd)}deg`, "--dip": `${dipOf(used)}px`, "--sway": "0deg" } as CSSProperties);
  const nudge = useRef(0);

  useEffect(() => {
    goal.current = { turn: turnOf(usd), dip: dipOf(used) };
    paint();
  }, [usd, used]);
  // What's put down off the middle sets the pan swaying a little.
  useEffect(() => {
    nudge.current = (Math.random() < 0.5 ? -1 : 1) * 9;
  }, [month.bots, month.visits > 0, month.ci > 0]);

  useEffect(() => {
    const box = el.current!;
    const now = { turn: goal.current.turn, dip: goal.current.dip, sway: 0 };
    const v = { turn: 0, dip: 0, sway: 0 };
    return play(box, (_, dt) => {
      const to = { ...goal.current, sway: 0 };
      v.sway += nudge.current;
      nudge.current = 0;
      for (const k of ["turn", "dip", "sway"] as const) {
        if (still()) {
          now[k] = to[k];
          continue;
        }
        const [pull, drag] = k === "turn" ? [70, 13] : k === "dip" ? [90, 12] : [26, 3.2];
        v[k] += ((to[k] - now[k]) * pull - v[k] * drag) * dt;
        now[k] += v[k] * dt;
      }
      box.style.setProperty("--turn", `${now.turn.toFixed(2)}deg`);
      box.style.setProperty("--dip", `${now.dip.toFixed(2)}px`);
      box.style.setProperty("--sway", `${now.sway.toFixed(3)}deg`);
    });
  }, []);

  const heads = Math.min(month.bots, SEATS);
  const more = month.bots - heads;
  return (
    <div ref={el} className="ps-scale" style={first.current}>
      <span aria-hidden className="ps-rope" />
      <Dial />
      <div aria-hidden className="ps-pull">
        <svg viewBox="0 0 480 190" className="ps-chains"><path d="M240-60v76M240 22 26 190M240 22 454 190" /><circle cx="240" cy="22" r="6" /></svg>
        <div className="ps-load" data-many={heads > 3 || undefined} style={{ "--heads": heads } as CSSProperties}>
          {heads > 0 && (
            <span className="ps-heads">
              {CREW.slice(0, heads).map((bot, i) => (
                <span key={bot.name} className="ps-head">
                  <LiveBot seed={bot.seed} color={bot.color} doing={awake(i) ? "editing" : "asleep"} />
                  {!awake(i) && <i>z</i>}
                </span>
              ))}
            </span>
          )}
          {more > 0 && <span className="ps-more">+{more}</span>}
          {month.visits > 0 && <Website asleep={!web} />}
          {month.ci > 0 && <Checks />}
        </div>
        <svg viewBox="0 0 480 84" className="ps-pan"><path d="M14 8h452c-14 46-92 74-226 74S28 54 14 8z" /><path d="M4 8h472" className="ps-lip" /></svg>
      </div>
    </div>
  );
}
