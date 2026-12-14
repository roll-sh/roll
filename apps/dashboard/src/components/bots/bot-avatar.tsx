import { useReducedMotion } from "@roll/brand";
import { useEffect, useId, useMemo, useRef, useState } from "react";
import type { Avatar, DisplayState } from "@/lib/bots-api";
import type { Activity } from "@/lib/bot-activity";
import { botFace, type Expression, type FaceRect } from "@/lib/bot-face";
import { colorVars, seedOf, useBotLook } from "@/lib/bot-color";
import { Head, type HeadSpec } from "@/lib/bot-head";
import { hexPath, type HexProfile } from "@/lib/bot-hex";
import { type Behaviour, behaviourOf, frameOf, restPose, rigOf, temperament } from "@/lib/bot-motion";
import { STATES } from "@/lib/bot-state";

/** The ring's or dot's colour for a state; none when Done (and Thinking reads as Working's). */
const TONE: Partial<Record<DisplayState, string>> = {
  thinking: "text-accent",
  working: "text-accent",
  needs_you: "text-accent",
  blocked: "text-muted",
  failed: "text-danger",
};

/** What the lids say (`data-eyes`): half shut on hold, shut when it failed or sleeps. */
const LIDS: Partial<Record<Behaviour, Expression>> = { blocked: "low", failed: "shut", asleep: "shut" };

// Keep a single readable ring around the outermost points, including detached pieces
// such as the halo. A ring around each individual part would close the gaps at 24px.
const FRAME: HexProfile = [50, -1, 10, 90, 101, 14];

/** Whether a class list sets the box's size (`size-24`, `lg:w-64`), so the picture scales to it rather than to `size`. */
const sizedBy = (className?: string) => !!className && /(^|\s)([\w-]+:)*(size|w|h)-/.test(className);

/** A name for the face: the same bot is the same face everywhere it appears. */
export const botSeed = (owner: string, handle: string) => seedOf(owner, handle);

/**
 * The head's motion: a `Head` on the page's one ticker, made after the first paint (the rest
 * pose, as the server drew it) and told of every change. With reduced motion it joins no ticker
 * and writes each state's rest pose as the state changes.
 */
function useHead(root: React.RefObject<HTMLSpanElement | null>, spec: HeadSpec, picture: string) {
  const head = useRef<Head | null>(null);
  const latest = useRef(spec);
  latest.current = spec;
  useEffect(() => {
    const svg = root.current?.querySelector("svg");
    if (!root.current || !svg) return;
    const one = (s: string) => svg.querySelector<SVGElement>(`[data-part=${s}]`);
    const all = (s: string) => [...svg.querySelectorAll<SVGElement>(`[data-part=${s}]`)];
    const h = new Head({ root: root.current, head: one("head"), shell: all("shell"), features: one("features"), eyes: one("eyes"), eye: all("eye"), mouth: all("mouth") }, latest.current);
    head.current = h;
    return () => {
      h.stop();
      head.current = null;
    };
  }, [root, picture]);
  const { behaviour, reduced, look, rig, temperament: tm } = spec;
  useEffect(() => {
    head.current?.set(latest.current);
  }, [behaviour, reduced, look, rig, tm]);
}

/**
 * A bot's picture (docs/code/bots.md §10.1). A person is a round field of dots and an org a
 * rounded square of them; a bot is a **face in a hexagon** in its own colour (`useBotLook`: the
 * one picked, else one its neighbours don't have). Each build has its own hexagon and plates,
 * with light features on ink and ink on colour. The ring surrounds the entire silhouette. An
 * uploaded image is clipped to the same hexagon, and is the face.
 *
 * It's a teammate at the next desk: the head (the hexagon and everything in it) moves as one body,
 * with depth, and what it does says what the bot is doing. Thinking, it tilts its head and looks
 * up and away; working, it reads along lines, looks around, nods over the keys, leans in to watch a
 * command, or talks (`activity`, from `activityOf(live.step)`); needing you, it turns to you and
 * nods once; on hold, head down and eyes half shut; failed, one small shake, then eyes shut; done,
 * one nod. At rest it blinks now and then and turns a little toward a pointer that comes near (with
 * `look`, on from 96 px, wherever the pointer is). `asleep` (off or paused): head down, eyes shut,
 * dimmed. Reduced motion holds each state's pose, still. With `state`, from 24 px up a 1.5 px ring
 * says it (accent while busy or asking, muted while blocked, danger when failed, none when done)
 * and breathes only while busy; below 24 px it's a 6 px dot at the lower right. The ring and dot
 * are the frame: they never move with the head. The "bot" chip goes beside its name wherever it's
 * named.
 *
 * `waiting`: a part that hasn't started (a goal's child before its turn): dimmed, the head at rest
 * and still, and no ring or dot whatever `state` says.
 *
 * `size` is in px. A `className` may carry spacing or opacity; one that sizes it (`size-24
 * lg:size-64`) draws it at `size` and lets it scale, its hairline staying one pixel.
 */
export function BotAvatar({
  owner,
  handle,
  avatar,
  size = 40,
  state,
  activity,
  asleep = false,
  waiting = false,
  look,
  className,
}: {
  owner: string;
  handle: string;
  avatar?: Avatar | null;
  size?: number;
  state?: DisplayState;
  /** What it's doing while it works (`activityOf(live.step)`); "writing" also while it thinks. */
  activity?: Activity | null;
  /** The bot is off or paused: head down, eyes shut, dimmed. */
  asleep?: boolean;
  /** A part that hasn't started: dimmed, the head at rest and still, no ring. */
  waiting?: boolean;
  /** At rest, the head and eyes follow the pointer wherever it is. On from 96 px unless said otherwise. */
  look?: boolean;
  className?: string;
}) {
  const id = useId().replace(/:/g, "");
  const s = size;
  const root = useRef<HTMLSpanElement>(null);
  const { seed, image, color } = useBotLook(owner, handle, avatar);
  const tint = colorVars(color);
  const behaviour = behaviourOf({ state, activity, asleep, waiting });
  const face = useMemo(() => (image ? null : botFace(seed, s)), [image, seed, s]);
  const rig = useMemo(() => rigOf(face, s), [face, s]);
  const tm = useMemo(() => temperament(seed), [seed]);
  const reduced = useReducedMotion();
  useHead(root, { behaviour, rig, temperament: tm, look: look ?? s >= 96, reduced }, `${s}:${image ?? seed}`);
  // The pose React draws is the first one (the server's, and hydration's): after that the head
  // moves the picture itself, and a render must not put an old pose back under it.
  const [first] = useState(behaviour);
  const frame = useMemo(() => frameOf(restPose(first, tm), rig), [first, tm, rig]);

  const tone = state && !waiting ? TONE[state] : undefined;
  // A ring or dot stays while the picture shows a state at all, so one that starts (Done →
  // Working) or ends fades rather than pops, in the colour it last had.
  const kept = useRef(tone);
  if (tone) kept.current = tone;
  const marked = !!state && !waiting && !!kept.current;
  const ring = marked && s >= 24;
  const dot = marked && s < 24;
  // The ring sits 2 px outside the hexagon (3 px from 64 px up), 1.5 px wide, drawn past the box
  // (the svg's overflow shows), so a ring never moves what's around the avatar.
  const gap = s >= 64 ? 3 : 2;
  const busy = state && !waiting ? STATES[state].busy : false;
  const px = (n: number) => (n * s).toFixed(2);
  const outline = hexPath(s, face?.design.body ? 0 : -0.5, face?.design.profile);
  const plateScale = `scale(${s / 100})`;
  const cutout = face?.design.cutout;
  const mouthColor = face?.design.inset || cutout === "mouth" ? tint.fill : tint.ink;
  const lightEyes = face?.design.inset || !!face?.design.mask || cutout === "eyes";
  const rect = (r: FaceRect) => ({ x: px(r.x), y: px(r.y), width: px(r.w), height: px(r.h), rx: px(r.r) });
  // Generous: the image moves inside its hexagon as the head turns, so it's drawn a little larger.
  const bleed = 0.07 * s;
  return (
    <span
      ref={root}
      aria-hidden
      data-bot-avatar
      data-waiting={waiting || undefined}
      className={`relative block shrink-0 ${className ?? ""}`}
      style={sizedBy(className) ? undefined : { width: s, height: s }}
    >
      <svg viewBox={`0 0 ${s} ${s}`} className={`block size-full overflow-visible transition-opacity duration-300 ease-out ${asleep ? "opacity-60" : waiting ? "opacity-45" : state === "failed" ? "opacity-75" : ""}`}>
        <g data-part="head" transform={frame.head || undefined}>
          {image ? (
            <>
              <defs>
                <clipPath id={`hex${id}`}>
                  <path d={hexPath(s)} />
                </clipPath>
              </defs>
              <path data-part="shell" transform={frame.shell || undefined} d={outline} className="fill-panel" />
              <g data-part="shell" transform={frame.shell || undefined} clipPath={`url(#hex${id})`}>
                <g data-part="features" transform={frame.features || undefined}>
                  <image href={image} x={-bleed} y={-bleed} width={s + 2 * bleed} height={s + 2 * bleed} preserveAspectRatio="xMidYMid slice" />
                </g>
              </g>
              <path data-part="shell" transform={frame.shell || undefined} d={outline} fill="none" className="stroke-line-2" strokeWidth={1} vectorEffect="non-scaling-stroke" />
            </>
          ) : (
            face && (
              <>
                <g data-part="shell" transform={frame.shell || undefined}>
                  {face.design.body && <path d={face.design.body} transform={plateScale} fill={tint.fill} fillRule="evenodd" />}
                  <path d={outline} fill={face.design.inset ? tint.ink : tint.fill} data-color={color} />
                  {face.design.detail && <path d={face.design.detail} transform={plateScale} fill={tint.ink} />}
                  {(face.design.shell || face.mark) && (
                    <>
                      <defs>
                        <clipPath id={`hex${id}`}>
                          <path d={outline} />
                        </clipPath>
                      </defs>
                      <g clipPath={`url(#hex${id})`}>
                        {/* A little fill shows through the outer plate, so its edge reads on a dark sidebar. */}
                        {face.design.shell && <path d={face.design.shell} transform={plateScale} fill={tint.ink} opacity={0.88} />}
                        {face.mark && <path d={face.mark} transform={plateScale} fill={cutout === "mark" ? tint.fill : tint.ink} />}
                      </g>
                    </>
                  )}
                </g>
                <g data-part="features" transform={frame.features || undefined} fill={mouthColor}>
                  {face.design.mask && <path d={face.design.mask} transform={plateScale} fill={tint.ink} />}
                  {face.dots.map((d, i) => (
                    <circle key={i} data-part="mouth" transform={frame.mouth[i] || undefined} cx={px(d.x)} cy={px(d.y)} r={px(d.r)} />
                  ))}
                  {face.bars.map((m, i) => (
                    <rect key={`g${i}`} data-part="mouth" transform={frame.mouth[i] || undefined} {...rect(m)} />
                  ))}
                  {face.mouth && <rect data-part="mouth" transform={frame.mouth[0] || undefined} {...rect(face.mouth)} />}
                  {face.smile && (
                    <g data-part="mouth" transform={frame.mouth[0] || undefined}>
                      <path d={face.smile.d} transform={`scale(${s})`} fill="none" stroke={mouthColor} strokeWidth={face.smile.w} strokeLinecap="round" />
                    </g>
                  )}
                  <g data-part="eyes" transform={frame.eyes || undefined} data-eyes={LIDS[behaviour] ?? "rest"}>
                    {face.eyes.map((e, i) => (
                      <g key={i} data-part="eye" fill={lightEyes || (cutout === "left" && i === 0) ? tint.fill : tint.ink} transform={frame.eye[i] || undefined}>
                        {e.lid && <rect {...rect(e.lid)} />}
                        {face.eyeKind === "arc" ? (
                          <path d="M0.03 0.65Q0.5 -0.65 0.97 0.65C1.1 1 0.8 1.15 0.69 0.87Q0.5 0.35 0.31 0.87C0.2 1.15 -0.1 1 0.03 0.65Z" transform={`translate(${px(e.x)} ${px(e.y)}) scale(${px(e.w)} ${px(e.h)})`} />
                        ) : (
                          <rect {...rect(e)} transform={e.angle ? `rotate(${e.angle} ${px(e.x + e.w / 2)} ${px(e.y + e.h / 2)})` : undefined} />
                        )}
                      </g>
                    ))}
                  </g>
                </g>
              </>
            )
          )}
        </g>
        {ring && (
          <g className={`transition-opacity duration-200 ease-out motion-reduce:transition-none ${tone ? "" : "opacity-0"}`}>
            <path
              d={hexPath(s, gap + 0.75, face?.design.body ? FRAME : face?.design.profile)}
              fill="none"
              stroke="currentColor"
              strokeWidth={1.5}
              vectorEffect="non-scaling-stroke"
              className={`${tone ?? kept.current} transition-colors duration-200 ease-out ${busy ? "pulse-dot" : ""}`}
              style={{ transformOrigin: "center" }}
              data-ring={tone ? state : undefined}
            />
          </g>
        )}
      </svg>
      {dot && (
        <span
          data-dot={tone ? state : undefined}
          className={`absolute block transition-opacity duration-200 ease-out motion-reduce:transition-none ${tone ? "" : "opacity-0"}`}
          style={{ right: s < 20 ? -1 : 0, bottom: s < 20 ? -1 : 0 }}
        >
          <span className={`block size-1.5 rounded-full bg-current shadow-[0_0_0_1.5px_var(--bg)] transition-colors duration-200 ease-out ${tone ?? kept.current} ${busy ? "pulse-dot" : ""}`} />
        </span>
      )}
    </span>
  );
}
