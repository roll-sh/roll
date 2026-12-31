import type { CSSProperties, ReactNode } from "react";
import { ClaudeLogo, OpenAILogo } from "@/components/agents/provider-logos";
import { botFace } from "@/lib/bot-face";
import { hexPath } from "@/lib/bot-hex";
import type { Behaviour } from "@/lib/bot-motion";
import { BOTS, type Bot } from "../bots";
import { LiveBot } from "../building/live-bot";

/**
 * The one thing you remember from each product's page, small: a drawing that does its trick while
 * `on`. They're drawn here for this size and share nothing with the pages. A drawing is `w` by `h` of
 * its own units (`--u`, all-products.css), stands on its bottom edge, and moves in CSS only, so under
 * reduced motion it simply shows how the trick ends.
 */

interface Drawn {
  w: number;
  h: number;
  draw: (on: boolean) => ReactNode;
}

const Art = ({ w, h, className = "", children }: { w: number; h: number; className?: string; children: ReactNode }) => (
  <svg viewBox={`0 0 ${w} ${h}`} className={className}>{children}</svg>
);

/** A living bot in a drawing `w` by `h`: `x` and `y` are its top left corner, `size` its width. */
function Seat({ of: [w, h], x, y, size, bot, doing, className = "" }: { of: [number, number]; x: number; y: number; size: number; bot: Bot; doing?: Behaviour; className?: string }) {
  return (
    <span className={`al-seat ${className}`} style={{ left: `${(x / w) * 100}%`, top: `${(y / h) * 100}%`, width: `${(size / w) * 100}%` }}>
      <LiveBot seed={bot.seed} color={bot.color} doing={doing} />
    </span>
  );
}

/** A bot's face printed on something. */
function Printed({ bot, x, y, size, fill, ink }: { bot: Bot; x: number; y: number; size: number; fill: string; ink: string }) {
  const { design, eyes } = botFace(`bot:${bot.seed}`, 100);
  return (
    <g transform={`translate(${x} ${y}) scale(${size / 100})`} fill={fill}>
      {design.body && <path d={design.body} />}
      <path d={hexPath(100, design.profile)} />
      {eyes.map((e) => <rect key={e.x} x={e.x * 100} y={e.y * 100} width={e.w * 100} height={e.h * 100} rx={e.w * 50} fill={ink} />)}
    </g>
  );
}

const PIP: Bot = { name: "Pip", seed: "shape_sprout_dot", color: "teal" };
const KIT: Bot = { name: "Kit", seed: "shape_lynx_dot", color: "violet" };
const NOVA: Bot = { name: "Nova", seed: "shape_screen_dot", color: "blue" };

const nth = (n: number) => ({ "--n": n }) as CSSProperties;
const times = (n: number) => Array.from({ length: n }, (_, i) => i);

/** Who's in which window of the building, by its number from the top left. */
const TENANTS: [number, Bot][] = [[1, BOTS.juno], [3, BOTS.otto], [5, KIT], [6, BOTS.bit], [8, BOTS.rex], [10, BOTS.clam]];

export const THINGS: Record<string, Drawn> = {
  // The gelato shop: shut until somebody comes, then it's open.
  apps: {
    w: 172,
    h: 200,
    draw: (on) => (
      <>
        <Art w={172} h={200}>
          <path d="M72 46h28l-14 42z" className="al-cone" />
          <path d="M76 50l16 20M83 47l11 15M96 50L80 70M89 47L77 62" className="al-waffle" />
          <circle cx="86" cy="36" r="17" className="al-pink" />
          <circle cx="86" cy="17" r="14.5" className="al-mint al-scoop" style={nth(0)} />
          <circle cx="86" cy="1" r="12" className="al-cream al-scoop" style={nth(1)} />
          <rect x="16" y="98" width="140" height="102" className="al-5" />
          <rect x="28" y="112" width="116" height="52" className="al-room" />
        </Art>
        <Seat of={[172, 200]} x={62} y={117} size={48} bot={BOTS.bit} doing={on ? "done" : "asleep"} className="al-keeper" />
        <Art w={172} h={200}>
          <g className="al-shutter">
            <rect x="28" y="112" width="116" height="52" className="al-3" />
            <path d="M28 122h116M28 132h116M28 142h116M28 152h116" className="al-line" />
          </g>
          <rect x="18" y="162" width="136" height="9" className="al-1" />
          <text x="86" y="190" className="al-text al-mid" fontSize="15">gelato</text>
          {times(7).map((i) => <path key={i} d={`M${9 + i * 22} 84h22v22a11 11 0 0 1-22 0z`} className={i % 2 ? "al-2" : "al-1"} />)}
        </Art>
      </>
    ),
  },
  // The building with a bot in every other window, one of which has something to say.
  agents: {
    w: 150,
    h: 204,
    draw: (on) => (
      <>
        <Art w={150} h={204}>
          <rect x="10" y="12" width="124" height="192" className="al-5" />
          <rect x="4" y="4" width="136" height="11" className="al-2" />
          {times(12).map((i) => {
            const tenant = TENANTS.find(([at]) => at === i)?.[1];
            return (
              <rect
                key={i} x={20 + (i % 3) * 36} y={27 + Math.floor(i / 3) * 44} width="32" height="34"
                className={tenant ? "al-lit" : "al-window"} style={{ ...nth(i), "--bot": tenant && `var(--bot-${tenant.color})` } as CSSProperties}
              />
            );
          })}
        </Art>
        {TENANTS.map(([i, bot]) => <Seat key={i} of={[150, 204]} x={23 + (i % 3) * 36} y={32 + Math.floor(i / 3) * 44} size={26} bot={bot} doing={on ? "asking" : "busy"} />)}
        <Art w={150} h={204} className="al-says">
          <path d="M108 50h52a9 9 0 0 1 9 9v18a9 9 0 0 1-9 9h-42l-12 10V59" className="al-1" />
          <text x="138" y="73" className="al-ink al-mid" fontSize="15">Done!</text>
        </Art>
      </>
    ),
  },
  // The headline that's main, and the next change landing on it.
  code: {
    w: 184,
    h: 160,
    draw: (on) => (
      <>
        <Art w={184} h={160}>
          <path d="M0 139h62v21H0zM65 139h52v21H65zM120 139h64v21h-64z" className="al-5" />
          <path d="M8 116h72v20H8zM83 116h93v20H83z" className="al-4" />
          <rect x="8" y="58" width="168" height="55" rx="7" className="al-1" />
          <text x="92" y="101" className="al-ink al-mid" fontSize="50">main</text>
          <g className="al-1"><rect x="14" y="33" width="58" height="22" rx="4" /><rect x="14" y="33" width="6" height="22" style={{ fill: "var(--bot-green)" }} /></g>
          <g className="al-lands al-1"><rect x="76" y="33" width="50" height="22" rx="4" /><rect x="76" y="33" width="6" height="22" style={{ fill: "var(--bot-pink)" }} /></g>
        </Art>
        <Seat of={[184, 160]} x={128} y={9} size={49} bot={BOTS.clam} doing={on ? "done" : "idle"} className="al-hop" />
      </>
    ),
  },
  // A bot on its own copy. What it throws away is still there in the real one.
  postgres: {
    w: 186,
    h: 168,
    draw: (on) => (
      <>
        <Art w={186} h={168}>
          <rect x="52" y="42" width="134" height="126" rx="9" className="al-5" />
          <text x="124" y="63" className="al-text" fontSize="13">real</text>
          {times(5).map((i) => <path key={i} d={`M124 ${80 + i * 18}h50`} className="al-row" />)}
        </Art>
        <Seat of={[186, 168]} x={24} y={11} size={62} bot={BOTS.rex} doing={on ? "running" : "idle"} />
        <Art w={186} h={168}>
          <rect y="68" width="110" height="100" rx="9" className="al-1" />
          <text x="11" y="88" className="al-ink" fontSize="13">Rex’s copy</text>
          {times(4).map((i) => <rect key={i} x="11" y={98 + i * 16} width={88 - (i % 2) * 22} height="8" rx="2" className="al-thrown al-2" style={nth(i)} />)}
        </Art>
      </>
    ),
  },
  // The plug comes out, goes back in, and the number is still there.
  redis: {
    w: 186,
    h: 136,
    draw: () => (
      <Art w={186} h={136}>
        <g className="al-plug">
          <path d="M-14 130C14 130 -8 82 34 82" className="al-cable" />
          <path d="M80 72h26v6H80zM80 88h26v6H80z" className="al-2" />
          <rect x="30" y="60" width="54" height="46" rx="11" className="al-4" />
          <path d="M42 67v32M50 67v32M58 67v32" className="al-line" />
        </g>
        <rect x="88" y="20" width="98" height="116" rx="15" className="al-1" />
        <rect x="100" y="33" width="74" height="60" rx="7" className="al-screen" />
        <text x="137" y="76" className="al-count al-mid" fontSize="38">42</text>
        <text x="137" y="117" className="al-ink al-mid" fontSize="13">visits</text>
      </Art>
    ),
  },
  // The cat's photo goes in the bin and comes back out.
  storage: {
    w: 150,
    h: 192,
    draw: () => (
      <Art w={150} h={192}>
        <ellipse cx="75" cy="106" rx="54" ry="11" className="al-4" />
        {/* What's in the bin is inside it. */}
        <clipPath id="al-bin"><path d="M-40-60h230v166H129l-12 82a42 6 0 0 1-84 0l-12-82h-61z" /></clipPath>
        <g clipPath="url(#al-bin)"><g className="al-photo">
          <g transform="rotate(-6 75 60)">
            <rect x="29" y="4" width="92" height="112" className="al-paper" />
            <path d="M36 11h78v78H36z" className="al-pink" />
            <path d="M46 89V34l17 12h24l17-12v55z" fill="#17131a" />
            <ellipse cx="64" cy="61" rx="8" ry="9" fill="#a6cf3a" /><ellipse cx="86" cy="61" rx="8" ry="9" fill="#a6cf3a" />
            <ellipse cx="64" cy="61" rx="2.4" ry="7" fill="#17131a" /><ellipse cx="86" cy="61" rx="2.4" ry="7" fill="#17131a" />
            <path d="M71.500 72h7L75 76z" className="al-pink" />
            <path d="M40 70l13 2M40 78l13-2M110 70l-13 2M110 78l-13-2" stroke="#f4f0ee" strokeWidth="1.300" />
          </g>
        </g></g>
        <path d="M21 106a54 11 0 0 0 108 0l-12 82a42 6 0 0 1-84 0z" className="al-4" />
        <path d="M39 114l9 77M57 117l5 75M75 117v75M93 117l-5 75M111 114l-9 77M24 128a52 10 0 0 0 102 0M27 150a49 9 0 0 0 96 0M30 170a45 8 0 0 0 90 0" className="al-mesh" />
        <path d="M21 106a54 11 0 0 0 108 0" className="al-rim" />
      </Art>
    ),
  },
  // Spelt wrong, and the lamp is found.
  search: {
    w: 204,
    h: 172,
    draw: () => (
      <Art w={204} h={172}>
        <path d="M112 44L68 118h108z" className="al-beam" />
        <path d="M130 118h52a5 5 0 0 0-5-6h-42a5 5 0 0 0-5 6z" className="al-yellow" />
        <g className="al-arm">
          <path d="M156 114L172 68" className="al-pole" />
          <g className="al-neck">
            <path d="M172 68L128 32" className="al-pole" />
            <path d="M136 22l-13 27-25-8c2-17 20-29 38-19z" className="al-yellow" />
            <circle cx="172" cy="68" r="6" className="al-3" />
          </g>
        </g>
        <rect x="1.500" y="119.500" width="201" height="51" rx="13" className="al-field" />
        <circle cx="25" cy="143" r="7.500" className="al-glass" /><path d="M30.500 148.500l6 6" className="al-glass" />
        <text x="47" y="152" className="al-text al-wrong" fontSize="21">yelow lmap</text>
        <text x="47" y="152" className="al-text al-right" fontSize="21">yellow lamp</text>
      </Art>
    ),
  },
  // The table to the horizon, and a million rows more.
  nosql: {
    w: 204,
    h: 172,
    draw: () => (
      <>
        <Art w={204} h={172}>
          <text x="102" y="26" className="al-text al-mid al-few" fontSize="25">12,480,309</text>
          <text x="102" y="26" className="al-text al-mid al-many" fontSize="25">13,480,309</text>
        </Art>
        <span className="al-far"><span /></span>
        <Art w={204} h={172}>
          <rect y="146" width="204" height="26" rx="3" className="al-1" />
          <text x="10" y="164" className="al-ink" fontSize="14">yours</text>
          <path d="M68 159h70M156 159h36" className="al-inkline" />
        </Art>
      </>
    ),
  },
  // Sam asks, and there's nothing to send any more.
  secrets: {
    w: 196,
    h: 142,
    draw: () => (
      <Art w={196} h={142}>
        <path d="M22 0h146a22 22 0 0 1 22 22v44a22 22 0 0 1-22 22H22L0 104V22A22 22 0 0 1 22 0z" className="al-4" />
        <text x="18" y="37" className="al-text" fontSize="23">can you send</text>
        <text x="18" y="67" className="al-text" fontSize="23">me the .env?</text>
        <rect x="97" y="46" width="52" height="28" rx="3" className="al-marker" />
        <g className="al-file">
          <path d="M112 97h27l11 11v34h-38z" className="al-1" /><path d="M139 97v11h11" className="al-fold" />
          <text x="131" y="132" className="al-ink al-mid" fontSize="13">.env</text>
        </g>
        <g className="al-answer">
          <path d="M104 100h70a18 18 0 0 1 18 18v24h-88a18 18 0 0 1-18-18v-6a18 18 0 0 1 18-18z" className="al-1" />
          <text x="139" y="127" className="al-ink al-mid" fontSize="17">no need</text>
        </g>
      </Art>
    ),
  },
  // The day's planet: asleep at three, and by seven it's done.
  tasks: {
    w: 200,
    h: 182,
    draw: (on) => (
      <>
        <Art w={200} h={182} className="al-sky">
          <g className="al-moon"><circle cx="100" cy="24" r="21" className="al-1" /><circle cx="93" cy="19" r="4.500" className="al-crater" /><circle cx="107" cy="30" r="6" className="al-crater" /></g>
          <g className="al-sun"><circle cx="100" cy="24" r="16" className="al-1" /><path d="M100-4v7M100 45v7M72 24h7M121 24h7M80 4l5 5M115 39l5 5M80 44l5-5M115 9l5-5" className="al-ray" /></g>
          <path d="M6 182a94 70 0 0 1 188 0z" className="al-4" />
          <text x="100" y="166" className="al-text al-mid al-few" fontSize="21">03:00</text>
          <text x="100" y="166" className="al-text al-mid al-many" fontSize="21">07:00</text>
          <path d="M42 74v51M158 92v32M42 116h116" className="al-bed" />
          <rect x="46" y="96" width="42" height="14" rx="6" className="al-1" />
        </Art>
        <Seat of={[200, 182]} x={52} y={56} size={52} bot={PIP} doing={on ? "done" : "asleep"} className="al-sleeper" />
        <Art w={200} h={182}>
          <path d="M80 114v-8a12 12 0 0 1 12-12h52a12 12 0 0 1 12 12v8z" className="al-2" />
        </Art>
      </>
    ),
  },
  // Parcels in line, and whoever's free takes the next one.
  queues: {
    w: 216,
    h: 136,
    draw: (on) => (
      <>
        <Art w={216} h={136}>
          <rect x="1" y="112" width="214" height="23" rx="11.500" className="al-belt" />
          {times(8).map((i) => <g key={i} className="al-wheel"><circle cx={15 + i * 26.500} cy="123.500" r="7" /><path d={`M${11 + i * 26.500} 127.500l8-8`} /></g>)}
        </Art>
        <Seat of={[216, 136]} x={158} y={62} size={52} bot={BOTS.juno} doing={on ? "done" : "idle"} />
        <Art w={216} h={136} className="al-line-up">
          {times(3).map((i) => (
            <g key={i} className={i === 2 ? "al-taken" : "al-parcel"}>
              <path d={`M${-52 + i * 52} 78l8-8h38l-7 8zM${-13 + i * 52} 78l7-8v35l-7 7z`} className="al-3" />
              <path d={`M${-52 + i * 52} 78h39v34h-39z`} className="al-1" />
              <path d={`M${-38 + i * 52} 78h11v9h-11z`} className="al-2" />
            </g>
          ))}
        </Art>
      </>
    ),
  },
  // Everybody in the same river, each at their own place.
  streams: {
    w: 212,
    h: 134,
    draw: (on) => (
      <>
        <Art w={212} h={134}>
          <path d="M0 78q13-9 26.500 0t26.500 0 26.500 0 26.500 0 26.500 0 26.500 0 26.500 0 26.500 0v56H0z" className="al-5" />
          <path d="M0 78q13-9 26.500 0t26.500 0 26.500 0 26.500 0 26.500 0 26.500 0 26.500 0 26.500 0" className="al-shore" />
          <path d="M6 100h200M14 112h184M4 124h204" className="al-drops" />
          <g className="al-ringback"><ellipse cx="54" cy="80" rx="42" ry="12" /><ellipse cx="156" cy="80" rx="42" ry="12" /></g>
        </Art>
        <span className="al-float"><Seat of={[212, 134]} x={24} y={19} size={60} bot={BOTS.otto} doing={on ? "reading" : "idle"} /></span>
        <span className="al-float al-later"><Seat of={[212, 134]} x={126} y={19} size={60} bot={BOTS.zed} doing={on ? "reading" : "idle"} /></span>
        <Art w={212} h={134}>
          {([[54, "sky"], [156, "violet"]] as const).map(([x, color]) => (
            <g key={x} className="al-ring"><path d={`M${x - 42} 80a42 12 0 0 0 84 0`} /><path d={`M${x - 42} 80a42 12 0 0 0 84 0`} strokeDasharray="17 17" style={{ stroke: `var(--bot-${color})` }} /></g>
          ))}
          <g className="al-news"><rect x="0" y="101" width="50" height="24" rx="6" className="al-1" /><text x="25" y="118" className="al-ink al-mid" fontSize="14">sold!</text></g>
        </Art>
      </>
    ),
  },
  // The poster, half changed.
  previews: {
    w: 140,
    h: 186,
    draw: () => (
      <>
        <Art w={140} h={186}>
          <rect width="140" height="186" className="al-4" />
          <text x="13" y="34" className="al-text" fontSize="25">Kino</text>
          <Printed bot={BOTS.clam} x={22} y={58} size={96} fill="var(--al-3)" ink="var(--al-4)" />
          <text x="13" y="173" className="al-text" fontSize="12">Friday, 20:00</text>
        </Art>
        <Art w={140} h={186} className="al-after">
          <rect width="140" height="186" className="al-paper" />
          <text x="13" y="34" className="al-ink" fontSize="25">Kino</text>
          <Printed bot={BOTS.clam} x={22} y={58} size={96} fill="var(--bot-red)" ink="var(--bot-red-ink)" />
          <text x="13" y="173" className="al-ink" fontSize="12">Friday, 20:00</text>
        </Art>
        <span className="al-slider" />
      </>
    ),
  },
  // The row of doors. One is open, one opens, and one stays shut.
  access: {
    w: 206,
    h: 166,
    draw: (on) => (
      <>
        <Art w={206} h={166}>
          {times(3).map((i) => <path key={i} d={`M${i * 71} 166V0h64v166z`} className={i === 2 ? "al-5" : "al-inside"} />)}
        </Art>
        <Seat of={[206, 166]} x={7} y={100} size={52} bot={NOVA} />
        <Seat of={[206, 166]} x={78} y={100} size={52} bot={BOTS.bit} doing={on ? "done" : "waiting"} />
        <Art w={206} h={166}>
          <path d="M0 0l12 8v152l-12 6z" className="al-3" />
          <g className="al-door"><path d="M71 0h64v166H71z" className="al-4" /><path d="M81 12h44v58H81zM81 82h44v70H81z" className="al-panel" /><circle cx="126" cy="92" r="3.500" className="al-1" /></g>
          <path d="M142 0h64v166h-64z" className="al-4" /><path d="M152 12h44v58h-44zM152 82h44v70h-44z" className="al-panel" /><circle cx="197" cy="92" r="3.500" className="al-red" />
        </Art>
      </>
    ),
  },
  // The batteries: one runs out, and the next takes over.
  gateway: {
    w: 186,
    h: 152,
    draw: () => (
      <>
        <Art w={186} h={152}>
          {[0, 100].map((x, b) => (
            <g key={x} transform={`translate(${x} 0)`}>
              <rect x="27" width="32" height="10" rx="4" className="al-3" />
              <rect x="1.500" y="8.500" width="83" height="142" rx="13" className={b ? "al-cell al-next" : "al-cell"} />
              {times(5).map((i) => <rect key={i} x="11" y={57 + i * 17} width="64" height="12" rx="2.500" className={b ? "al-charge" : "al-drain"} style={nth(i)} />)}
            </g>
          ))}
        </Art>
        <ClaudeLogo className="al-logo text-(--logo-claude)" />
        <OpenAILogo className="al-logo al-second text-fg" />
      </>
    ),
  },
};

/** One product's thing, doing its trick while `on`. Its size is `--u`'s to say. */
export function Thing({ slug, on }: { slug: string; on: boolean }) {
  const { w, h, draw } = THINGS[slug];
  return (
    <span aria-hidden className={`al-thing al-is-${slug}`} data-on={on || undefined} style={{ "--w": w, "--h": h } as CSSProperties}>
      {draw(on)}
    </span>
  );
}
