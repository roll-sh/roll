import { useReducedMotion } from "@roll/brand";
import { useEffect, useId, useMemo, useRef, useState } from "react";
import type { Avatar, DisplayState } from "@/lib/bots-api";
import type { Activity } from "@/lib/bot-activity";
import { botFace, type Expression } from "@/lib/bot-face";
import { colorVars, seedOf, useBotLook } from "@/lib/bot-color";
import { Head, type HeadSpec } from "@/lib/bot-head";
import { hexPath } from "@/lib/bot-hex";
import { type Behaviour, behaviourOf, frameOf, restPose, rigOf, temperament } from "@/lib/bot-motion";

/** Only an interruption gets a marker. The face itself shows the work. */
const TONE: Partial<Record<DisplayState, string>> = {
  blocked: "text-muted",
  failed: "text-danger",
};

/** What the lids say (`data-eyes`): half shut on hold, shut when it failed or sleeps. */
const LIDS: Partial<Record<Behaviour, Expression>> = { blocked: "low", failed: "shut", asleep: "shut" };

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
    const h = new Head({ root: root.current, head: one("head"), shell: all("shell"), features: one("features"), eyes: one("eyes"), eye: all("eye") }, latest.current);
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
 * A bot has a borderless silhouette and two eyes, or an uploaded picture clipped to a hexagon.
 * The head acts out the live step (docs/code/bots.md §10.1). Only an interruption gets a dot.
 * A sizing class such as `size-24 lg:size-64` scales the picture drawn at `size`.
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
  paused = false,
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
  /** A part that hasn't started: dimmed, the head at rest and still. */
  waiting?: boolean;
  /** Show the current activity's still pose when its containing demo is paused. */
  paused?: boolean;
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
  useHead(root, { behaviour, rig, temperament: tm, look: look ?? s >= 96, reduced: reduced || paused }, `${s}:${image ?? seed}`);
  // The pose React draws is the first one (the server's, and hydration's): after that the head
  // moves the picture itself, and a render must not put an old pose back under it.
  const [first] = useState(behaviour);
  const frame = useMemo(() => frameOf(restPose(first, tm), rig), [first, tm, rig]);

  const tone = state && !waiting ? TONE[state] : undefined;
  // Fade an interruption's marker out in its last colour when work resumes.
  const kept = useRef(tone);
  if (tone) kept.current = tone;
  const dot = !!state && !waiting && !!kept.current;
  const px = (n: number) => (n * s).toFixed(2);
  const outline = hexPath(s, face?.design.profile);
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
      <svg viewBox={`0 0 ${s} ${s}`} className={`block size-full overflow-visible transition-opacity duration-300 ease-out motion-reduce:transition-none ${asleep ? "opacity-60" : waiting ? "opacity-45" : state === "failed" ? "opacity-75" : ""}`}>
        <g data-part="head" transform={frame.head || undefined}>
          {image ? (
            <>
              <defs>
                <clipPath id={`hex${id}`}>
                  <path d={outline} />
                </clipPath>
              </defs>
              <path data-part="shell" transform={frame.shell || undefined} d={outline} className="fill-panel" />
              <g data-part="shell" transform={frame.shell || undefined} clipPath={`url(#hex${id})`}>
                <g data-part="features" transform={frame.features || undefined}>
                  <image href={image} x={-bleed} y={-bleed} width={s + 2 * bleed} height={s + 2 * bleed} preserveAspectRatio="xMidYMid slice" />
                </g>
              </g>
            </>
          ) : (
            face && (
              <>
                <g data-part="shell" transform={frame.shell || undefined}>
                  {face.design.body && <path d={face.design.body} transform={`scale(${s / 100})`} fill={tint.fill} />}
                  <path d={outline} fill={tint.fill} data-color={color} />
                </g>
                <g data-part="features" transform={frame.features || undefined}>
                  <g data-part="eyes" fill={tint.ink} transform={frame.eyes || undefined} data-eyes={LIDS[behaviour] ?? "rest"}>
                    {face.eyes.map((e, i) => (
                      <g key={i} data-part="eye" transform={frame.eye[i] || undefined}>
                        <rect x={px(e.x)} y={px(e.y)} width={px(e.w)} height={px(e.h)} rx={px(e.w / 2)} />
                      </g>
                    ))}
                  </g>
                </g>
              </>
            )
          )}
        </g>
      </svg>
      {dot && (
        <span
          data-dot={tone ? state : undefined}
          className={`absolute right-0 bottom-0 block rounded-full bg-current transition-[color,opacity] duration-200 ease-out motion-reduce:transition-none ${s < 24 ? "size-1" : "size-1.5"} ${s < 48 ? "translate-1/2" : ""} ${tone ?? kept.current} ${tone ? "" : "opacity-0"}`}
        />
      )}
    </span>
  );
}
