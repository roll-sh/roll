import { horizonBands, type MarkState } from "@roll/brand";
import { useState } from "react";
import stageLand from "@/assets/marketing/stage-land.webp";
import { BotAvatar } from "@/components/bots/bot-avatar";
import type { Activity } from "@/lib/bot-activity";
import { colorVars } from "@/lib/bot-color";
import type { DisplayState } from "@/lib/bots-api";
import { DitherScape } from "./dither-scape";

/** The bots of the home page's hero and the sign-in page, in the order they sit. */
export const CREW = [
  { name: "Pip", seed: "shape_sprout_dot", color: "teal" },
  { name: "Nova", seed: "shape_screen_dot", color: "blue" },
  { name: "Kit", seed: "shape_lynx_dot", color: "violet" },
] as const;

const LID = horizonBands();

/**
 * One of the crew at its laptop, coming up `delay` ms in from behind the edge it sits on. Its parent
 * gives the width and clips the bottom; the hands type inside a `.sandbox-demo` (globals.css).
 */
export function CrewBot({ seat, delay, state, activity = null, asleep, paused, look }: { seat: number; delay: number; state: DisplayState; activity?: Activity | null; asleep?: boolean; paused?: boolean; look?: boolean }) {
  const { seed, color } = CREW[seat];
  const shade = `color-mix(in oklab, ${colorVars(color).fill} 78%, var(--bg))`;
  return (
    <div className="stage-bot absolute inset-0" style={{ animationDelay: `${delay}ms` }} data-typing={!asleep && (activity === "editing" || activity === "writing")}>
      <BotAvatar
        owner="roll" handle={seed} avatar={{ kind: "generated", seed, color }} size={100}
        className="absolute top-0 left-[11%] aspect-square w-[78%]"
        state={state} activity={activity} asleep={asleep} paused={paused} look={look}
      />
      <svg viewBox="0 0 100 88" className="absolute inset-0 size-full">
        <rect x="24" y="58" width="52" height="34" rx="4" className="fill-panel-2 stroke-line-2" />
        <g transform="translate(42.5 65) scale(.15)" className="fill-fg">
          {LID.map((band) => <path key={band.y1} d={band.d} />)}
        </g>
        <ellipse cx="19" cy="83" rx="8" ry="6.5" fill={shade} className="sandbox-hand" data-a="" />
        <ellipse cx="81" cy="83" rx="8" ry="6.5" fill={shade} className="sandbox-hand" data-a="" style={{ animationDelay: "-0.2s" }} />
      </svg>
    </div>
  );
}

/**
 * The hills to either side of the crew. They come with the page as a still until the canvas has
 * drawn them, and stay one where it can't. `className` places it; its size is the still's
 * (`.stage-land` in globals.css).
 */
export function CrewLand({ state, className }: { state: MarkState; className: string }) {
  const [drawn, setDrawn] = useState(false);
  return (
    <>
      {/* A mask is fetched with CORS, so its preload is too, or it would load twice. */}
      <link rel="preload" as="image" type="image/webp" href={stageLand} crossOrigin="anonymous" />
      <div aria-hidden className={`stage-sky absolute left-1/2 -z-10 h-[34rem] w-screen -translate-x-1/2 opacity-70 [mask-image:linear-gradient(to_bottom,black_60%,transparent)] ${className}`}>
        {!drawn && <div className="stage-land absolute inset-0 bg-muted" />}
        <DitherScape state={state} valley onDrawn={setDrawn} />
      </div>
    </>
  );
}
