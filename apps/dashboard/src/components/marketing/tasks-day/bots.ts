import type { BotColor } from "@/lib/bot-color";
import { botFace } from "@/lib/bot-face";
import { hexPath } from "@/lib/bot-hex";
import { fillOf, HUE, inkOf, oklch } from "../building/palette";

/**
 * The bots of the day: the app's own silhouettes (lib/bot-face.ts), standing on their feet. Unlike a
 * `Head` they walk, jump, fall over and hold things, so a pose here is a whole body's.
 */
export interface Bot {
  seed: number;
  fill: string;
  ink: string;
  hand: string;
  hex: Path2D | null;
  body: Path2D | null;
  eyeY: number;
  gap: number;
  eyeW: number;
  eyeH: number;
  /** Where it stands, in the 100 units of its silhouette. */
  foot: number;
}

function bot(build: string, [eyeW, eyeH]: [number, number], foot: number, color: BotColor, seed: number): Bot {
  const { design } = botFace(`bot:shape_${build}_day`, 100);
  const [l, c, h] = HUE[color];
  // jsdom and the server have no Path2D, and draw nothing anyway.
  const paths = typeof Path2D !== "undefined";
  return {
    seed,
    fill: fillOf(color),
    ink: inkOf(color),
    hand: oklch(l * 0.86, c * 0.86, h),
    hex: paths ? new Path2D(hexPath(100, design.profile)) : null,
    body: paths && design.body ? new Path2D(design.body) : null,
    eyeY: (design.eyeY ?? 0.5) * 100,
    gap: (design.eyeGap ?? 0.29) * 100,
    eyeW,
    eyeH,
    foot,
  };
}

export const makeCrew = () => ({
  pip: bot("sprout", [11.5, 16], 92, "teal", 1.3),
  juno: bot("rabbit", [10.5, 21], 91, "pink", 4.1),
  bit: bot("pixel", [12, 20], 90, "green", 7.7),
  otto: bot("jelly", [10.8, 17.1], 92, "sky", 2.9),
  kit: bot("lynx", [12, 17], 91, "violet", 5.6),
  nova: bot("screen", [12, 20], 88, "blue", 9.2),
});
export type Crew = ReturnType<typeof makeCrew>;

/** Who a visitor's own jobs go to, in turn. */
export const makeHands = (): Bot[] => [
  bot("crown", [11.5, 20], 88, "yellow", 3.3),
  bot("crab", [12, 20], 84, "red", 8.4),
  bot("saucer", [10, 17], 86, "violet", 6.2),
  bot("stack", [11, 22], 90, "lime", 1.9),
  bot("screen", [12, 20], 88, "blue", 9.2),
  bot("lynx", [12, 17], 91, "pink", 5.1),
];

export interface Pose {
  /** Degrees. */
  tilt?: number;
  /** Radians, around its middle. */
  roll?: number;
  turn?: number;
  pitch?: number;
  eyeX?: number;
  eyeY?: number;
  open?: number;
  sx?: number;
  sy?: number;
  lift?: number;
  /** Where its hands are, in its own size. */
  hands?: [x: number, y: number][];
}

export type Ctx = CanvasRenderingContext2D;

export function drawHand(g: Ctx, who: Bot, x: number, y: number, size: number) {
  g.fillStyle = who.hand;
  g.beginPath();
  g.ellipse(x, y, size * 0.088, size * 0.074, 0, 0, Math.PI * 2);
  g.fill();
}

/** Draws it standing on (x, y), `size` across. The eyes move further than the outline, so it turns its head. */
export function drawBot(g: Ctx, who: Bot, x: number, y: number, size: number, pose: Pose = {}) {
  if (!who.hex) return;
  const { tilt = 0, roll = 0, turn = 0, pitch = 0, eyeX = 0, eyeY = 0, open = 1, sx = 1, sy = 1, lift = 0, hands } = pose;
  g.save();
  g.translate(x, y - lift);
  if (roll) {
    g.translate(0, -size * 0.45);
    g.rotate(roll);
    g.translate(0, size * 0.45);
  }
  g.rotate((tilt * Math.PI) / 180);
  g.scale(sx, sy);
  g.save();
  g.scale(size / 100, size / 100);
  g.translate(-50 + turn * 1.4, -who.foot + pitch);
  g.fillStyle = who.fill;
  if (who.body) g.fill(who.body);
  g.fill(who.hex);
  g.fillStyle = who.ink;
  g.translate(turn * 5 + eyeX * 5, pitch * 4 + eyeY * 4);
  const narrow = 1 - Math.abs(turn) * 0.1;
  for (const side of [-1, 1]) {
    const w = who.eyeW * (1 + (1 - open) * 0.45);
    const h = Math.max(3.4, who.eyeH * open);
    g.beginPath();
    g.roundRect(50 + (side * who.gap * narrow) / 2 - w / 2, who.eyeY - h / 2 + (1 - open) * 3, w, h, Math.min(w, h) / 2);
    g.fill();
  }
  g.restore();
  for (const [hx, hy] of hands ?? []) drawHand(g, who, hx * size, hy * size, size);
  g.restore();
}

export function box(g: Ctx, x: number, y: number, w: number, h: number, r: number, colour: string) {
  g.fillStyle = colour;
  g.beginPath();
  g.roundRect(x, y, w, h, r);
  g.fill();
}
