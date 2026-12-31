import { CircleAlert, CircleArrowUp, Ellipsis, LoaderCircle, Lock, Plus } from "lucide-react";
import { memo, type CSSProperties, type ReactNode } from "react";
import { LINKABLE } from "@/lib/linkable";
import type { ResourceKind } from "@/lib/workspace-api";
import { usd } from "@/lib/workspace-resources";
import { colourOf, Face } from "../../resource/face";
import { cardWidth, type Says } from "./facts";
import { widthOf } from "./measure";

/** What a card asks of the canvas it's on. */
export type Asks = {
  open: (key: string) => void;
  /** The names its row has no room for, at their number; nothing: the pointer left it. `now`: pressed. */
  rest: (key: string, title: string, all?: readonly Linked[], at?: Element, now?: boolean) => void;
  menu: (key: string, at: Element) => void;
  connect: (key: string, at: Element) => void;
  /** Makes what's only asked for so far. */
  make: (key: string) => void;
  /** Lets that go, or the card of what's gone. */
  drop: (key: string) => void;
};
export type Linked = Pick<Says, "key" | "kind" | "logo" | "name">;

/** A name, cut in its middle where it doesn't fit: what tells ledger-14 from ledger-41 is its end. */
function Name({ of }: { of: string }) {
  // What's after its last dash, where that's short.
  const end = of.length > 8 ? (/[-_.][^-_.]{1,4}$/.exec(of)?.[0].length ?? 4) : 0;
  const cut = of.length - end;
  return (
    <span className="pc-name" title={of}>
      <span>{of.slice(0, cut)}</span>
      {end > 0 && <span>{of.slice(cut)}</span>}
    </span>
  );
}

const W = 276;
/** Every branch and where it came from. When isn't on the list, so the way they split says only from which. */
function Branches({ all }: { all: NonNullable<Says["branches"]> }) {
  const shown = all.slice(0, 3);
  const y = (i: number) => 7 + i * 17;
  const x = (i: number) => 14 + i * 22;
  return (
    <>
      <svg className="pc-draw" viewBox={`0 0 ${W} 48`} data-card-drawing="" aria-hidden="true">
        <path d={`M1,${y(0)}H176`} stroke="currentColor" strokeWidth="2" strokeLinecap="round" />
        <path
          d={shown.map((b, i) => (b.from === null ? "" : `M${x(i)},${y(Math.min(b.from, i - 1))}V${y(i) - 7}Q${x(i)},${y(i)} ${x(i) + 7},${y(i)}H176`)).join("")}
          fill="none"
          stroke="currentColor"
          strokeWidth="1.25"
          opacity=".6"
        />
        {shown.map((b, i) => (
          <g key={i}>
            {b.from !== null && <circle cx={x(i)} cy={y(Math.min(b.from, i - 1))} r="2.75" fill="currentColor" />}
            <text x="186" y={y(i) + 4}>
              {i === 2 && all.length > 3 ? `${all.length - 2} more` : b.name.length > 15 ? b.name.slice(0, 14) + "…" : b.name}
            </text>
          </g>
        ))}
      </svg>
      {/* From further away there's no room to draw them. */}
      <span className="pc-mid pc-instead">
        <span>{all.length} branches</span>
      </span>
    </>
  );
}

function Middle({ says: s }: { says: Says }) {
  if (s.branches) return <Branches all={s.branches} />;
  if (s.filled)
    return (
      <span className="pc-mid">
        <svg viewBox="0 0 180 8" preserveAspectRatio="none" data-card-drawing="" aria-hidden="true">
          <rect width="180" height="8" rx="2" fill="currentColor" opacity=".16" />
          <rect width={Math.max(2, 180 * s.filled.share)} height="8" rx="2" fill="currentColor" opacity=".8" />
        </svg>
        {s.filled.line}
      </span>
    );
  return s.line ? (
    <span className="pc-mid" title={s.line}>
      <span>{s.line}</span>
    </span>
  ) : null;
}

/** How it is, as its page says it. */
function State({ says: s, spent }: { says: Says; spent: number | null | undefined }) {
  return (
    <span className="pc-foot" data-tone={s.tone}>
      {s.tone === "busy" ? <LoaderCircle className="pc-spin" /> : s.tone === "bad" ? <CircleAlert /> : s.state && <i />}
      <span className="pc-state">{s.state}</span>
      {s.toDeploy ? (
        <em title="Changes to deploy">
          <CircleArrowUp /> <span>Changes to deploy</span>
        </em>
      ) : (
        s.note && <small>{s.note}</small>
      )}
      {!!spent && <small className="pc-cost">{usd(spent)}</small>}
    </span>
  );
}

/** The row of names, in px (canvas.css): what's before each, its logo and the room after that, and how big they're set. On a card, from further away, and in a phone's list. */
const row = { near: { gap: 8, logo: 17, size: 11.5, least: 10, sides: 30 }, far: { gap: 7, logo: 15, size: 10.5, sides: 24 }, phone: { gap: 14, logo: 18, size: 13, sides: 62 } };
const never = 99;
const others = (n: number, of: number) => (of < n ? "+" + of : of === 1 ? "1 other" : of + " others");
/**
 * From how near on `n` names fit whole, for every `n`, the shortest first and with how many are left
 * after them. A name is there or it isn't: none is cut short.
 */
function froms(label: string, names: readonly number[], { gap, logo }: { gap: number; logo: number }, near: (fixed: number, text: number) => number) {
  let fixed = 0,
    text = widthOf(label, 440);
  const from = [0, ...names].map((name, n) => {
    if (n) {
      fixed += gap + logo;
      text += name;
    }
    const left = names.length - n;
    return left ? near(fixed + gap, text + widthOf(others(n ? never : 0, left), 440)) : near(fixed, text);
  });
  for (let n = from.length - 2; n >= 0; n--) from[n] = Math.min(from[n], from[n + 1]);
  from[0] = 0;
  return from;
}

/** What it uses, or what uses it, and a number for those there's no room for. Pointing at one brings its line and its card forward (`data-to`); a press is the card's own, as everywhere on it. */
function Links({ says: s, linked, alone, phone, asks }: { says: Says; linked: readonly Linked[]; alone: boolean; phone: boolean; asks: Asks }) {
  if (!linked.length) return alone ? <div className="pc-links" data-alone="">No app here is connected to it</div> : null;
  const label = s.kind === "service" ? "Uses" : s.kind === "repo" ? "Deploys" : s.kind === "ci" ? "Tests" : "Used by";
  const short = [...linked].sort((a, b) => widthOf(a.name, 440) - widthOf(b.name, 440));
  const widths = short.map((o) => widthOf(o.name, 440));
  const near = phone
    ? froms(label, widths, row.phone, (fixed, text) => (row.phone.sides + fixed + text * row.phone.size <= document.documentElement.clientWidth ? 0 : never))
    : froms(label, widths, row.near, (fixed, text) => {
        // Further away the letters are set larger, so none is drawn under 10 px (`--small`).
        const size = (cardWidth - row.near.sides - fixed) / text;
        return size < row.near.size ? never : row.near.least / size + 0.0004;
      });
  const away = froms(label, widths, row.far, (fixed, text) => (row.far.sides + fixed + text * row.far.size) / cardWidth + 0.0004);
  return (
    <div className="pc-links">
      <span>{label}</span>
      {linked.map((o) => {
        const n = short.indexOf(o) + 1;
        if (phone && near[n]) return;
        return (
          <span key={o.key} className="pc-to" data-to={o.key} style={{ "--near": near[n], "--far": away[n] } as CSSProperties}>
            <Face kind={o.kind} logo={o.logo} size={13} />
            <span>{o.name}</span>
          </span>
        );
      })}
      {short.map((_, n) => {
        // Only where so many fit and no more do.
        if (phone ? near[n] || !near[n + 1] : near[n] === near[n + 1] && away[n] === away[n + 1]) return;
        const rest = linked.filter((o) => short.indexOf(o) >= n);
        const show = (e: { currentTarget: Element }, now?: boolean) => asks.rest(s.key, `${s.name}: ${label.toLowerCase()}`, rest, e.currentTarget, now);
        const more = others(n ? never : 0, rest.length);
        if (phone)
          return (
            <button key={n} type="button" tabIndex={-1} aria-label={`Show ${rest.length} more`} className="pc-to" onClick={(e) => show(e, true)}>
              {more}
            </button>
          );
        return (
          // The names are all here for whoever has them read out.
          <span
            key={n}
            aria-hidden="true"
            className="pc-to"
            style={{ "--near": near[n], "--near-to": near[n + 1], "--far": away[n], "--far-to": away[n + 1] } as CSSProperties}
            onMouseEnter={(e) => show(e)}
            onMouseLeave={() => asks.rest(s.key, "")}
          >
            {more}
          </span>
        );
      })}
    </div>
  );
}

/** The card's own sizes from further away, in px on the screen (canvas.css): its sides, the dot, the state, the number and its unit, an environment's number and name, and what a button has around its words. */
const far = { sides: 20, dot: 13, state: 11, gap: 8, number: 12.5, unit: 10.5, sign: 16, env: 11.5, name: 10, lock: 13, between: 6, button: 19, face: 20 };
type Fits = { "--word": number; "--unit": number; "--number": number; "--envs": number; "--asks": number; "--room": number };
const near = (px: number) => Math.ceil((px / cardWidth) * 1000) / 1000 + 0.0004;
/**
 * From how near there's room for the word for how it is, the number, and its unit: each is there or it
 * isn't, and nothing is cut short. Memory goes on without its unit (how many processors), a count never does:
 * a 7 says nothing, so there the word goes first.
 */
function fits(s: Says, press: readonly string[], face?: boolean): Partial<Fits> {
  const word = widthOf(s.state, 480) * far.state + far.gap;
  if (press.length) {
    const room = press.reduce((sum, says) => sum + widthOf(says, 480) * far.state + far.button, 0) + (face ? far.face : 0);
    // What it needs beside it takes the number's place.
    return { "--asks": near(far.sides / 2 + far.sign + word + room), "--room": room, "--word": never, "--unit": never, "--number": never };
  }
  // The names under their numbers: as wide as they are, and two lines high.
  if (s.envs) {
    const shown = s.envs.slice(0, 3);
    const wide = shown.reduce((sum, e) => sum + Math.max(widthOf(String(e.secrets), 540) * far.env + (e.protected ? far.lock : 0), widthOf(e.name, 420) * far.name), 0);
    return { "--envs": Math.max(0.55, near(far.sides + far.between * (shown.length - 1) + wide)) };
  }
  if (!s.figure) return {};
  const [value, unit] = s.figure;
  const number = far.sides + far.dot + (s.toDeploy ? far.sign : 0) + widthOf(value, 560) * far.number;
  const all = number + widthOf(" " + unit, 420) * far.unit;
  const counts = !/[A-Z]{2}|%/.test(value);
  return { "--word": near((counts ? all : number) + word), "--unit": near(counts ? all : all + word), "--number": counts ? near(all) : 0 };
}

/** What others say on a card: a face over its corner, what's wrong with it in a word or two, or something to press in its foot. */
/** `line`: said in place of what the card says about itself. */
/** `foot`: the button, and its words, which are measured: from further away it's only there where it fits beside how the card is. `face`: somebody's face is in it too. */
export type Marks = { corner?: ReactNode; wrong?: string; line?: string; foot?: { button: ReactNode; says: string; face?: boolean } };

export const Node = memo(function Node({
  says,
  linked,
  spent,
  at,
  size,
  look,
  current,
  removes,
  connects,
  alone = false,
  bare = false,
  marks,
  asks,
}: {
  says: Says;
  linked: readonly Linked[];
  spent: number | null | undefined;
  /** Its middle; none in a phone's list. */
  at?: { x: number; y: number };
  size: { w: number; h: number };
  /** quiet, active, selected, moving: any of them, in words. */
  look: string;
  /** It's open beside the canvas. */
  current: boolean;
  /** They may take it off the canvas for everybody. */
  removes: boolean;
  connects: boolean;
  /** Nothing is connected to it, as far as the apps here say. Only said while somebody looks at it. */
  alone?: boolean;
  /** On a page that only shows it: no menu, and no stop for the keyboard. */
  bare?: boolean;
  marks?: Marks;
  asks: Asks;
}) {
  // What's wrong takes the word's place, so nothing green stands beside it. That it runs all the same comes after, where there's room.
  const wrong = says.wrong ?? (says.tone === "bad" ? undefined : marks?.wrong);
  const s: Says = {
    ...says,
    ...(wrong && { tone: "bad", state: wrong, toDeploy: false, note: marks?.foot ? undefined : says.state }),
    ...(marks?.line && { line: marks.line, branches: undefined, filled: undefined }),
  };
  const [value, unit] = s.figure ?? [];
  // What to press in its foot, where that's the canvas's own to say: taken off first, then what goes on.
  const own = s.staged ? (s.staged === "creating" ? undefined : s.made ? ["Leave it out", "Put it here"] : ["Remove", s.staged === "failed" ? "Try again" : "Create"]) : s.over && removes ? ["Take it off"] : undefined;
  const cost = !s.gone && !!spent && `${usd(spent)} this month so far`;
  const style: CSSProperties & { "--kind": string } & Partial<Fits> = {
    "--kind": colourOf(s.kind),
    ...fits(s, own ?? (marks?.foot ? [marks.foot.says] : []), marks?.foot?.face),
    ...(at ? { width: size.w, height: size.h, left: at.x - size.w / 2, top: at.y - size.h / 2 } : { minHeight: size.h }),
  };
  // Its "+" is in there too, as "Connect to…".
  const menu = !bare && !s.staged && !(s.over && removes);
  return (
    <div
      className="pc-node"
      data-card=""
      data-card-key={s.key}
      data-kind={s.kind}
      data-look={look || undefined}
      data-tone={s.tone}
      data-tall={size.h > 140 || undefined}
      data-staged={s.staged}
      data-asked={own ? "own" : marks?.foot ? "" : undefined}
      tabIndex={-1}
      // The page that closes gives the focus back to the card.
      onFocus={(e) => e.target === e.currentTarget && e.currentTarget.querySelector("button")!.focus({ preventScroll: true })}
      // What lies over the card and is nothing to press, a face on its corner, is still the card.
      onClick={(e) => !(e.target as Element).closest("button, a") && asks.open(s.key)}
      style={style}
    >
      <button type="button" tabIndex={bare ? -1 : undefined} className="pc-card" data-card-face="" title={[s.why, cost].filter(Boolean).join(". ") || undefined} aria-label={[[s.name, s.what].filter(Boolean).join(" "), s.state, s.why, ...(s.envs ?? []).map((e) => `${e.secrets} in ${e.name}`), cost].filter(Boolean).join(", ")} aria-keyshortcuts={menu ? "M" : undefined} aria-current={current || undefined} onClick={() => asks.open(s.key)}>
        <span className="pc-top">
          <span className="pc-title" data-card-title="">
            <Face kind={s.kind} logo={s.logo} size={32} />
            <span>
              <strong>
                <Name of={s.name} /> {s.what && <i>{s.what}</i>}
              </strong>
              {s.sub && <small title={s.at || s.sub}>{s.sub}</small>}
            </span>
          </span>
          {value && (
            <span className="pc-figure">
              <b data-card-number="">{value}</b>
              <small>{unit}</small>
            </span>
          )}
        </span>
        <Middle says={s} />
        <State says={s} spent={s.gone || marks?.foot ? null : spent} />
      </button>
      {s.envs && (
        <div className="pc-envs" aria-hidden="true">
          {s.envs.slice(0, 3).map((e) => (
            <span key={e.slug}>
              <b>{e.secrets}</b>
              <span>{e.name}</span>
              {e.protected && <Lock />}
            </span>
          ))}
          <em>{s.envs.length === 1 ? "1 environment" : `${s.envs.length} environments`}</em>
        </div>
      )}
      <Links says={s} linked={linked} alone={alone && !s.staged && !s.gone && s.kind !== "service" && !!LINKABLE[s.kind as ResourceKind] && /\b(active|selected)\b/.test(look)} phone={!at} asks={asks} />
      {menu && (
        // Tab goes from card to card: M opens this one's on the card it's at.
        <button type="button" tabIndex={-1} className="pc-more" title="More (M)" aria-label={"More for " + s.name} onClick={(e) => asks.menu(s.key, e.currentTarget)}>
          <Ellipsis size={16} />
        </button>
      )}
      {marks?.corner && <div className="pc-marks">{marks.corner}</div>}
      {own ? (
        <div className="pc-asked">
          <button type="button" onClick={() => asks.drop(s.key)}>{own[0]}</button>
          {own[1] && <button type="button" data-main="" onClick={() => asks.make(s.key)}>{own[1]}</button>}
        </div>
      ) : (
        marks?.foot && <div className="pc-asked">{marks.foot.button}</div>
      )}
      {connects && (
        <button type="button" tabIndex={menu ? -1 : undefined} className="pc-port" onClick={(e) => asks.connect(s.key, e.currentTarget)} aria-label={"Connect " + s.name}>
          <Plus size={14} />
        </button>
      )}
    </div>
  );
});
