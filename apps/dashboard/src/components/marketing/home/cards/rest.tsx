import { ClaudeLogo, GeminiLogo, OpenAILogo } from "@/components/agents/provider-logos";
import type { Bot } from "../../bots";
import { BOTS } from "../../bots";
import { Thing } from "../../all-products/things";
import { spelled, useCount } from "./first";
import { Art, chance, Face, KIT, NOVA, nth, pick, PIP, Seat, times, tint, useBeat } from "./kit";

/** The cat's photo goes in the bin and comes back out (all-products/things.tsx). */
export const Storage = ({ on }: { on: boolean }) => <Thing slug="storage" on={on} />;
const Poster = ({ now }: { now?: boolean }) => (
  <g transform="translate(66 112)">
    <rect width="195" height="260" className={now ? "al-paper" : "al-4"} />
    <text x="18" y="46" className={now ? "al-ink" : "al-text"} fontSize="36">Kino</text>
    <Face bot={BOTS.clam} x={32} y={60} size={131} dim={!now} />
    <text x="18" y="220" className={now ? "al-ink" : "al-text"} fontSize="20">Friday</text>
    <text x="177" y="220" className={now ? "al-ink" : "al-text"} fontSize="20" textAnchor="end">20:00</text>
  </g>
);
/** The website as it is and as it's going to be, and a slider between the two. */
export const Previews = (_: { on: boolean }) => (
  <span className="hc-is-previews">
    <Art><Poster /></Art>
    <Art className="hc-after"><Poster now /></Art>
    <span className="hc-slider" />
  </span>
);

/** A lamp 100 by 150, its feet at the bottom. */
function Lamp({ is, color }: { is: "desk" | "table" | "hanging" | "tall"; color?: Bot["color"] }) {
  const c = color ? "hc-tint" : "hc-grey";
  const l = color ? "hc-tint-line" : "hc-grey-line";
  switch (is) {
    case "table":
      return <g style={color && tint(color)}><path d="M50 142V80" className={l} strokeWidth="9" /><path d="M26 150a24 12 0 0 1 48 0z" className={c} /><path d="M28 14h44l24 70H4z" className={c} /></g>;
    case "hanging":
      return <g style={color && tint(color)}><path d="M50 148V52" className={l} strokeWidth="7" /><path d="M24 150a26 9 0 0 1 52 0z" className={c} /><circle cx="50" cy="40" r="36" className={c} /></g>;
    case "tall":
      return <g style={color && tint(color)}><path d="M50 148V30" className={l} strokeWidth="7" /><path d="M26 150a24 8 0 0 1 48 0z" className={c} /><path d="M12 56a38 38 0 0 1 76 0z" className={c} /></g>;
    default:
      return <g><path d="M36 150h52a5 5 0 0 0-5-9h-42a5 5 0 0 0-5 9z" className="al-yellow" /><path d="M62 143L78 84L34 42" className="al-pole" strokeWidth="8" fill="none" /><path d="M46 26l-20 42-38-13c4-26 30-44 58-29z" className="al-yellow" /><circle cx="78" cy="84" r="8" className="al-3" /></g>;
  }
}

/** Spelt all wrong, and out of a shelf of lamps it's the yellow one that lights up. */
export function Search({ on: _ }: { on: boolean }) {
  return (
    <Art>
      <path d="M452 82L340 258h196z" className="hc-beam" />
      {([["table", 212, 1.02], ["tall", 326, 0.86], ["hanging", 550, 0.92]] as const).map(([is, x, s]) => <g key={is} className="hc-other" transform={`translate(${x} ${258 - 150 * s}) scale(${s})`}><Lamp is={is} /></g>)}
      <g className="hc-found"><g transform="translate(440 63) scale(1.3)"><Lamp is="desk" /></g></g>
      <rect x="196" y="258" width="444" height="66" rx="18" className="al-field hc-thick" />
      <circle cx="231" cy="289" r="10.500" className="al-glass hc-thick" /><path d="M239 297l9 9" className="al-glass hc-thick" />
      <text x="264" y="302" className="al-text al-wrong" fontSize="32">yelow lmap</text>
      <text x="264" y="302" className="al-text al-right" fontSize="32">yellow lamp</text>
    </Art>
  );
}

const PLANS = [ClaudeLogo, OpenAILogo, GeminiLogo];
/** Three plans. One runs out, the next takes over, and the bot never stops. */
export function Gateway({ on }: { on: boolean }) {
  const now = useBeat(on, 1900) + 1;
  return (
    <>
      <Seat x={62} y={212} size={126} bot={KIT} doing={on ? "running" : "editing"} />
      <Art>
        <path d="M80 304h90l7 60H73z" className="al-1" /><circle cx="125" cy="329" r="5" className="hc-apple" />
        {PLANS.map((Logo, i) => {
          const at = (((i - now) % 3) + 3) % 3;
          return (
            <g key={i} transform={`translate(${240 + i * 143} 123) scale(.88)`} className="hc-plan" data-is={["now", "next", "empty"][at]}>
              <rect x="44" y="-14" width="52" height="18" rx="6" className="hc-tip" />
              <rect width="140" height="238" rx="24" className="hc-cell" />
              <svg x="47" y="20" width="46" height="46"><Logo className={["text-(--logo-claude)", "text-fg", ""][i]} /></svg>
              {times(5).map((b) => <rect key={b} x="18" y={84 + b * 28} width="104" height="20" rx="5" className="hc-charge" style={nth(b)} />)}
            </g>
          );
        })}
      </Art>
    </>
  );
}

const TICK = "M-5 0.500l3.500 3.500 6.500-7.500";
/** Asleep at three. By seven it's up and the day is ticked off, like every other day. */
export function Tasks({ on }: { on: boolean }) {
  return (
    <>
      <Art>
        <g className="hc-moon"><circle cx="248" cy="136" r="29" className="al-1" /><circle cx="239" cy="129" r="6" className="al-crater" /><circle cx="257" cy="144" r="8" className="al-crater" /></g>
        <g className="hc-sun"><circle cx="248" cy="136" r="24" className="al-yellow" />{times(8).map((i) => <path key={i} d="M248 100v-10" transform={`rotate(${i * 45} 248 136)`} className="hc-ray" />)}</g>
        <ellipse cx="163.500" cy="420" rx="330" ry="180" className="al-4" />
        <path d="M78 166v82M252 200v46M78 232h174" className="al-bed" strokeWidth="8" />
        <rect x="84" y="202" width="66" height="24" rx="10" className="al-1" />
      </Art>
      <Seat x={92} y={140} size={80} bot={PIP} doing={on ? "done" : "asleep"} className="al-sleeper" />
      <Art>
        <path d="M134 230v-12a20 20 0 0 1 20-20h78a20 20 0 0 1 20 20v12z" className="al-2" />
        <text x="163.500" y="291" className="al-text al-mid al-few" fontSize="33">03:00</text>
        <text x="163.500" y="291" className="al-text al-mid al-many" fontSize="33">07:00</text>
        {times(7).map((i) => (
          <g key={i} transform={`translate(${49.500 + i * 38} 321)`}>
            <circle r="13" className="hc-day" />
            {i < 5 && <g className={i === 4 ? "hc-today" : ""}><circle r="13" className="al-1" /><path d={TICK} className="hc-tick" /></g>}
          </g>
        ))}
      </Art>
    </>
  );
}

/** Somebody's password. It's dots before anyone has read it, and the lock is shut. */
export function Secrets({ on }: { on: boolean }) {
  return (
    <>
      <Art><path d="M112 300v-126a51 51 0 0 1 102 0v46" className="hc-shackle" /></Art>
      <Seat x={222} y={128} size={88} bot={BOTS.zed} doing={on ? "searching" : "idle"} />
      <Art>
        <rect x="38" y="200" width="251" height="122" rx="24" className="al-1" />
        <rect x="58" y="224" width="211" height="74" rx="14" className="al-screen" />
        {times(8).map((i) => (
          <g key={i} transform={`translate(${79 + i * 24.200} 261)`}>
            <circle r="7.500" className="hc-hidden" style={nth(i)} />
            <text y="11" className="al-count al-mid hc-typed" fontSize="33" style={nth(i)}>{"sunshine"[i]}</text>
          </g>
        ))}
      </Art>
    </>
  );
}

/** Its feet are at 62, whatever its height. */
const Parcel = ({ h }: { h: number }) => (
  <g transform={`translate(0 ${48 - h})`}>
    <path d={`M0 14l11-12h54l-10 12zM55 14l10-12v${h}l-10 12z`} className="al-3" />
    <rect y="14" width="55" height={h} className="al-1" />
    <path d="M20 14h15v13H20z" className="al-2" />
  </g>
);
/** Parcels in a line. Whoever has their hands free takes the next one. */
export function Queues({ on }: { on: boolean }) {
  const beat = useBeat(on, 1000);
  return (
    <>
      <Art>
        <rect x="-700" y="300" width="872" height="30" rx="15" className="hc-belt" />
        {times(22).map((i) => <path key={i} d={`M${-8 - i * 38 + 162} 321l12-12`} className="hc-wheel" />)}
      </Art>
      {[BOTS.juno, BOTS.bit].map((bot, i) => <Seat key={bot.name} x={178 + i * 74} y={264} size={72} bot={bot} doing={(beat & 1) === i ? "running" : "idle"} />)}
      <Art>
        {times(12).map((i) => {
          const id = beat - 1 + i;
          // The one before last goes away, the last is on a head, and the rest wait.
          const at = i === 0 ? [186 + (id & 1) * 74, 120] : i === 1 ? [186 + (id & 1) * 74, 200] : [106 - (i - 2) * 74, 238];
          return <g key={id} className="hc-parcel" style={{ transform: `translate(${at[0]}px, ${at[1]}px)`, opacity: i ? 1 : 0 }}><Parcel h={38 + Math.round(chance(id * 3) * 40)} /></g>;
        })}
      </Art>
    </>
  );
}

const EARS: [Bot, number, number][] = [[BOTS.otto, 122, 262], [BOTS.rex, 192, 262], [BOTS.clam, 262, 262]];
/** Something's sold, it's said once, and everybody hears it. */
export function Streams({ on }: { on: boolean }) {
  return (
    <>
      <Art>
        {times(3).map((i) => <path key={i} d={`M${150 + i * 34} ${134 - i * 17}q${20 + i * 5} ${36 + i * 16} 0 ${72 + i * 32}`} className="hc-wave" style={nth(i)} />)}
        <g transform="translate(6 0) scale(.94)"><g className="hc-horn">
          <path d="M44 214l12 54h26l-12-58z" className="al-3" />
          <path d="M30 162l98-44v136l-98-44z" className="al-1" />
          <rect x="12" y="160" width="30" height="52" rx="10" className="al-2" />
          <ellipse cx="128" cy="186" rx="14" ry="68" className="al-4" />
        </g></g>
      </Art>
      {EARS.map(([bot, x, y]) => <Seat key={bot.name} x={x} y={y} size={64} bot={bot} doing={on ? "asking" : "reading"} />)}
      <Art>
        {EARS.map(([bot, x], i) => (
          <g key={bot.name} transform={`translate(${x} 222)`}><g className="hc-heard" style={nth(i)}>
            <path d="M10 0h44a9 9 0 0 1 9 9v14a9 9 0 0 1-9 9H38l-6 7-6-7H10a9 9 0 0 1-9-9V9a9 9 0 0 1 9-9z" className="al-1" /><text x="32" y="22" className="al-ink al-mid" fontSize="18">sold!</text>
          </g></g>
        ))}
      </Art>
    </>
  );
}

/** A table to the horizon. The number races, and yours is still right in front. */
export function Nosql({ on }: { on: boolean }) {
  const n = useCount(on, 12480309, 21863);
  return (
    <Art>
      <text x="163.500" y="150" className="al-text al-mid hc-figures" fontSize="49">{spelled(n)}</text>
      <rect x="14" y="282" width="299" height="46" rx="9" className="al-1" />
      <text x="32" y="312" className="al-ink" fontSize="21">yours</text>
      <path d="M112 305h92M230 305h62" className="hc-cells" />
    </Art>
  );
}

const DOOR = { w: 92, step: 101, x: 16, y: 112 };
/** A row of doors: one is open, one opens when it's asked, and one stays shut. */
export function Access({ on }: { on: boolean }) {
  const { w, step, x, y } = DOOR;
  const door = (i: number) => x + i * step;
  return (
    <>
      <Art>{times(2).map((i) => <rect key={i} x={door(i)} y={y} width={w} height="260" className="hc-inside" />)}</Art>
      <Seat x={door(0) + 14} y={260} size={72} bot={NOVA} doing="idle" />
      <Seat x={door(1) + 19} y={262} size={70} bot={BOTS.bit} doing={on ? "done" : "waiting"} />
      <Art>
        <path d={`M${door(0)} ${y}l15 12v240h-15z`} className="al-3" />
        <g className="hc-door" style={{ transformOrigin: `${door(1)}px 230px` }}><Door x={door(1)} knob="al-1" /></g>
        <Door x={door(2)} knob="al-red" />
      </Art>
    </>
  );
}
export const Door = ({ x, knob }: { x: number; knob: string }) => (
  <g transform={`translate(${x} ${DOOR.y})`}><rect width={DOOR.w} height="260" className="al-4" /><path d="M14 16h64v84H14zM14 118h64v120H14z" className="al-panel" /><circle cx="79" cy="130" r="5.500" className={knob} /></g>
);
