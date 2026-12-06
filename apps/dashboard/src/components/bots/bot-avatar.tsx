import { useId } from "react";
import type { Avatar, DisplayState } from "@/lib/bots-api";
import { hexDots, hexPath } from "@/lib/bot-hex";
import { STATES } from "@/lib/bot-state";

/** The ring's or dot's colour for a state; none when Done (and Thinking reads as Working's). */
const TONE: Partial<Record<DisplayState, string>> = {
  thinking: "text-accent",
  working: "text-accent",
  needs_you: "text-accent",
  blocked: "text-muted",
  failed: "text-danger",
};

/** A name for the face: the same bot is the same face everywhere it appears. */
export const botSeed = (owner: string, handle: string) => `bot:${owner.toLowerCase()}/${handle.toLowerCase()}`;

/**
 * A bot's picture (docs/code/bots.md §10.1): a hexagon, pointy at the top and bottom, where a person
 * is round and an org a rounded square. Its face is dots seeded by the bot on a hexagonal lattice
 * (`hexDots`), so the dots draw the hexagon as a person's draw their circle, or its uploaded image,
 * clipped to the hexagon. With `state`, from 24 px up a 1.5 px ring says it
 * (accent while busy or asking, muted while blocked, danger when failed, none when done), and the
 * ring breathes only while the bot is busy; below 24 px it's a 6 px dot at the lower right. The
 * "bot" chip goes beside its name wherever it's named, so the shape is never the only signal.
 *
 * `size` is in px; a `className` that sizes it (`size-24 lg:size-64`) draws it at `size` and lets it
 * scale, its hairline staying one pixel.
 */
export function BotAvatar({
  owner,
  handle,
  avatar,
  size = 40,
  state,
  className,
}: {
  owner: string;
  handle: string;
  avatar?: Avatar | null;
  size?: number;
  state?: DisplayState;
  className?: string;
}) {
  const id = useId().replace(/:/g, "");
  const s = size;
  const dots = avatar?.kind === "image" ? [] : hexDots(botSeed(owner, handle), s < 28 ? 3 : s < 72 ? 4 : 5, s < 28);
  const tone = state ? TONE[state] : undefined;
  const ring = !!tone && s >= 24;
  const dot = !!tone && s < 24;
  // The ring sits 2 px outside the hexagon (3 px from 64 px up), 1.5 px wide, drawn past the box
  // (the svg's overflow shows), so a ring never moves what's around the avatar.
  const gap = s >= 64 ? 3 : 2;
  const busy = state ? STATES[state].busy : false;
  return (
    <span
      aria-hidden
      data-bot-avatar
      className={`relative block shrink-0 ${className ?? ""}`}
      style={className ? undefined : { width: s, height: s }}
    >
      <svg viewBox={`0 0 ${s} ${s}`} className="block size-full overflow-visible">
        <defs>
          <clipPath id={`hex${id}`}>
            <path d={hexPath(s)} />
          </clipPath>
        </defs>
        <path d={hexPath(s, -0.5)} className="fill-panel" />
        {avatar?.kind === "image" ? (
          <image href={avatar.url} width={s} height={s} preserveAspectRatio="xMidYMid slice" clipPath={`url(#hex${id})`} />
        ) : (
          <g className="fill-fg" clipPath={`url(#hex${id})`}>
            {dots.map((d, i) => (
              <circle key={i} cx={(d.x * s).toFixed(2)} cy={(d.y * s).toFixed(2)} r={(d.r * s).toFixed(2)} opacity={d.opacity} />
            ))}
          </g>
        )}
        <path d={hexPath(s, -0.5)} fill="none" className="stroke-line-2" strokeWidth={1} vectorEffect="non-scaling-stroke" />
        {ring && (
          <path
            d={hexPath(s, gap + 0.75, s * 0.11)}
            fill="none"
            stroke="currentColor"
            strokeWidth={1.5}
            vectorEffect="non-scaling-stroke"
            className={`${tone} transition-colors duration-200 ease-out ${busy ? "pulse-dot" : ""}`}
            style={{ transformOrigin: "center" }}
            data-ring={state}
          />
        )}
      </svg>
      {dot && (
        <span
          data-dot={state}
          className={`absolute block size-1.5 rounded-full bg-current shadow-[0_0_0_1.5px_var(--bg)] transition-colors duration-200 ease-out ${tone} ${busy ? "pulse-dot" : ""}`}
          style={{ right: s < 20 ? -1 : 0, bottom: s < 20 ? -1 : 0 }}
        />
      )}
    </span>
  );
}
