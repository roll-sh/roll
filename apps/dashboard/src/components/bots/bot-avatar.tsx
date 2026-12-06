import { useReducedMotion } from "@roll/brand";
import { useEffect, useId, useRef, useState } from "react";
import type { Avatar, DisplayState } from "@/lib/bots-api";
import { botFace, type Expression } from "@/lib/bot-face";
import { hexPath } from "@/lib/bot-hex";
import { STATES } from "@/lib/bot-state";

/** The ring's or dot's colour for a state; none when Done (and Thinking reads as Working's). */
const TONE: Partial<Record<DisplayState, string>> = {
  thinking: "text-accent",
  working: "text-accent",
  needs_you: "text-accent",
  blocked: "text-muted",
  failed: "text-danger",
};

/** What the eyes do in a state: half shut while blocked, shut when it failed. */
const EYES: Partial<Record<DisplayState, Expression>> = { blocked: "low", failed: "shut" };

/** Whether a class list sets the box's size (`size-24`, `lg:w-64`), so the picture scales to it rather than to `size`. */
const sizedBy = (className?: string) => !!className && /(^|\s)([\w-]+:)*(size|w|h)-/.test(className);

/** A name for the face: the same bot is the same face everywhere it appears. */
export const botSeed = (owner: string, handle: string) => `bot:${owner.toLowerCase()}/${handle.toLowerCase()}`;

/** How far the eyes travel, as a share of the picture: side to side while busy, and toward the pointer. */
const TRAVEL = 0.034;

/**
 * The eyes follow the pointer on a large picture (a profile, the new-bot page): a short way, eased,
 * one write a frame. Nothing moves with reduced motion.
 */
function useLook(on: boolean, size: number) {
  const ref = useRef<SVGGElement>(null);
  const reduced = useReducedMotion();
  useEffect(() => {
    const g = ref.current;
    const svg = g?.ownerSVGElement;
    if (!on || reduced || !g || !svg) return;
    let frame = 0;
    let at: { x: number; y: number } | null = null;
    const draw = () => {
      frame = 0;
      if (!at) {
        g.style.transform = "";
        return;
      }
      const box = svg.getBoundingClientRect();
      if (!box.width) return;
      const dx = at.x - (box.left + box.width / 2);
      const dy = at.y - (box.top + box.height / 2);
      const far = Math.hypot(dx, dy);
      // Full travel from a picture's width away; nearer, in proportion.
      const reach = (Math.min(1, far / Math.max(box.width, 160)) * TRAVEL * size) / (far || 1);
      g.style.transform = `translate(${(dx * reach).toFixed(2)}px, ${(dy * reach).toFixed(2)}px)`;
    };
    const ask = () => {
      if (!frame) frame = requestAnimationFrame(draw);
    };
    const move = (e: PointerEvent) => {
      at = { x: e.clientX, y: e.clientY };
      ask();
    };
    const leave = () => {
      at = null;
      ask();
    };
    window.addEventListener("pointermove", move, { passive: true });
    document.documentElement.addEventListener("pointerleave", leave);
    return () => {
      window.removeEventListener("pointermove", move);
      document.documentElement.removeEventListener("pointerleave", leave);
      if (frame) cancelAnimationFrame(frame);
      g.style.transform = "";
    };
  }, [on, reduced, size]);
  return ref;
}

/**
 * A bot's picture (docs/code/bots.md §10.1). A person is a round field of dots and an org a
 * rounded square of them; a bot is a **face in a hexagon**: two eyes and a small mouth
 * (`botFace`), on a lit head or a dark one, so it reads as a bot at 16 px and from the corner of
 * an eye. An uploaded image is clipped to the same hexagon.
 *
 * It's alive, calmly: from 36 px the eyes blink now and then (each bot on its own beat), while the
 * bot is busy they travel side to side, and with `look` (on by default from 96 px) they follow
 * the pointer. Blocked half-shuts them; failed, or `asleep` (a bot that's off), shuts them. With
 * `state`, from 24 px up a 1.5 px ring says it (accent while busy or asking, muted while blocked,
 * danger when failed, none when done) and breathes only while busy; below 24 px it's a 6 px dot at
 * the lower right. The "bot" chip goes beside its name wherever it's named.
 *
 * `waiting`: a part that hasn't started (a goal's child before its turn): dimmed, the eyes at rest
 * and still (no blink, no travel, no look), and no ring or dot whatever `state` says.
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
  /** The bot is off: eyes shut, dimmed. */
  asleep?: boolean;
  /** A part that hasn't started: dimmed, eyes at rest and still, no ring. */
  waiting?: boolean;
  /** The eyes follow the pointer. On from 96 px unless said otherwise. */
  look?: boolean;
  className?: string;
}) {
  const id = useId().replace(/:/g, "");
  const s = size;
  const image = avatar?.kind === "image" ? avatar.url : null;
  const seed = avatar?.kind === "generated" && avatar.seed ? `bot:${avatar.seed}` : botSeed(owner, handle);
  const expression: Expression = asleep ? "shut" : waiting ? "rest" : ((state && EYES[state]) ?? "rest");
  const face = image ? null : botFace(seed, s, expression);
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
  // A bot that stops being busy finishes the sweep it's in (it ends with the eyes in the middle)
  // rather than snapping back.
  const scanning = !!busy && s >= 20;
  const [sweep, setSweep] = useState(scanning);
  const reduced = useReducedMotion();
  useEffect(() => {
    if (scanning) setSweep(true);
    else if (reduced) setSweep(false);
  }, [scanning, reduced]);
  const eyes = useLook(!!face && !waiting && (look ?? s >= 96) && expression === "rest", s);
  const px = (n: number) => (n * s).toFixed(2);
  // A lit head carries dark features; a dark head, lit ones.
  const ink = face?.lit ? "fill-bg" : "fill-fg";
  return (
    <span
      aria-hidden
      data-bot-avatar
      data-waiting={waiting || undefined}
      className={`relative block shrink-0 ${className ?? ""}`}
      style={sizedBy(className) ? undefined : { width: s, height: s }}
    >
      <svg viewBox={`0 0 ${s} ${s}`} className={`block size-full overflow-visible transition-opacity duration-200 ease-out ${asleep ? "opacity-60" : waiting ? "opacity-45" : ""}`}>
        {image ? (
          <>
            <defs>
              <clipPath id={`hex${id}`}>
                <path d={hexPath(s)} />
              </clipPath>
            </defs>
            <path d={hexPath(s, -0.5)} className="fill-panel" />
            <image href={image} width={s} height={s} preserveAspectRatio="xMidYMid slice" clipPath={`url(#hex${id})`} />
            <path d={hexPath(s, -0.5)} fill="none" className="stroke-line-2" strokeWidth={1} vectorEffect="non-scaling-stroke" />
          </>
        ) : (
          face && (
            <>
              <path
                d={hexPath(s, -0.5)}
                className={face.lit ? "fill-fg" : "fill-panel-2 stroke-line-2"}
                strokeWidth={face.lit ? 0 : 1}
                vectorEffect="non-scaling-stroke"
                data-head={face.lit ? "lit" : "dark"}
              />
              <g className={ink}>
                {face.dots.map((d, i) => (
                  <circle key={i} cx={px(d.x)} cy={px(d.y)} r={px(d.r)} opacity={d.opacity} />
                ))}
                {face.mouth && <rect x={px(face.mouth.x)} y={px(face.mouth.y)} width={px(face.mouth.w)} height={px(face.mouth.h)} rx={px(face.mouth.r)} />}
                <g ref={eyes} className="bot-look">
                  <g
                    className={`${scanning || sweep ? "bot-scan" : ""} ${s >= 36 && expression === "rest" && !waiting ? "bot-blink" : ""}`}
                    style={{ ["--bot-scan" as string]: `${px(TRAVEL)}px`, ["--bot-blink" as string]: `-${face.blink.toFixed(2)}s` }}
                    data-eyes={expression}
                    onAnimationIteration={(e) => e.animationName === "bot-scan" && !scanning && setSweep(false)}
                  >
                    {face.eyes.map((e, i) => (
                      <rect key={i} className="bot-eye" x={px(e.x)} y={px(e.y)} width={px(e.w)} height={px(e.h)} rx={px(e.r)} />
                    ))}
                  </g>
                </g>
              </g>
            </>
          )
        )}
        {ring && (
          <g className={`transition-opacity duration-200 ease-out motion-reduce:transition-none ${tone ? "" : "opacity-0"}`}>
            <path
              d={hexPath(s, gap + 0.75, s * 0.11)}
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
