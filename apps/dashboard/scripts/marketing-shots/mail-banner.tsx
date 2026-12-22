// The picture at the top of roll's mails, for mail-banner.mjs to take: Horizon over the hills, five
// bots and the logo. Only that script loads it (through the dev server), never the app.
import { RollLogo } from "@roll/brand";
import { createRoot } from "react-dom/client";
import { BotAvatar } from "@/components/bots/bot-avatar";
import { DitherScape } from "@/components/marketing/dither-scape";
import type { BotColor } from "@/lib/bots-api";

const HEIGHT = 246;
/** Each bot's middle and size in shares of the width, and how much of it is under the edge. */
const BOTS: { seed: string; color: BotColor; x: number; size: number; sunk: number }[] = [
  { seed: "shape_sprout_dot", color: "teal", x: 31, size: 21, sunk: 12 },
  { seed: "shape_jelly_dot", color: "pink", x: 71, size: 20, sunk: 8 },
  { seed: "shape_lynx_dot", color: "violet", x: 10, size: 27, sunk: 26 },
  { seed: "shape_rabbit_dot", color: "green", x: 91, size: 27, sunk: 28 },
  { seed: "shape_screen_dot", color: "blue", x: 51, size: 31, sunk: 24 },
];

function MailBanner() {
  return (
    <div id="mail-banner" style={{ position: "fixed", inset: "0 0 auto 0", height: HEIGHT, overflow: "hidden", background: "var(--bg)", zIndex: 1000 }}>
      <div style={{ position: "absolute", inset: "0 0 auto 0", height: 416 }}>
        <DitherScape />
      </div>
      {BOTS.map(({ seed, color, x, size, sunk }) => {
        const px = (size / 100) * HEIGHT * 1.7;
        return (
          <div key={seed} style={{ position: "absolute", left: `${x}%`, width: px, height: px, bottom: (-px * sunk) / 100, translate: "-50% 0" }}>
            <BotAvatar owner="roll" handle={seed} avatar={{ kind: "generated", seed, color }} size={160} className="size-full" state="done" />
          </div>
        );
      })}
      <div style={{ position: "absolute", top: 24, left: 20 }}>
        <RollLogo size={20} />
      </div>
    </div>
  );
}

export function mount() {
  createRoot(document.body.appendChild(document.createElement("div"))).render(<MailBanner />);
}
