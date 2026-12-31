import type { BotColor } from "@/lib/bot-color";
import { botFace } from "@/lib/bot-face";
import { Head } from "../building/head";
import { still } from "../building/ticker";
import { BOTS, type Bot } from "../bots";
import type { Block } from "./block";
import { fillOf, handOf } from "./colors";

/** The bots of the page: the home page's hero has the first three, `BOTS` the rest. */
export const CREW = {
  pip: { name: "Pip", seed: "shape_sprout_dot", color: "teal" },
  nova: { name: "Nova", seed: "shape_screen_dot", color: "blue" },
  kit: { name: "Kit", seed: "shape_lynx_dot", color: "violet" },
  ...BOTS,
} satisfies Record<string, Bot>;
export type CrewId = keyof typeof CREW;

type Act = "winds up" | "throws" | "catches" | "fixes";

/** A bot at the edge of the first screen: it throws its changes in, and gets a broken one back. */
export class Pusher {
  x = 0;
  y = 0;
  size = 0;
  /** Which edge it leans in from. */
  right = false;
  /** It has its own broken change in its hands. */
  sulks = false;
  readonly name: string;
  readonly color: BotColor;
  private readonly head: Head;
  private readonly eyes: { x: number; y: number; w: number; h: number }[];
  private act: { is: Act; at: number } | null = null;
  private lean = 0;
  private tilt = 0;
  private blush = 0;

  constructor(readonly id: CrewId) {
    const { name, seed, color } = CREW[id];
    this.name = name;
    this.color = color;
    this.head = new Head(seed, color, "idle");
    this.eyes = botFace(`bot:${seed}`, 100).eyes;
  }

  does(is: Act | null, at: number) {
    this.act = is && { is, at };
  }

  step(now: number, dt: number, clock: number, look: { x: number; y: number }) {
    const inward = this.right ? -1 : 1;
    const since = this.act ? clock - this.act.at : 0;
    let lean = 0;
    let tilt = 0;
    if (this.act?.is === "winds up") [lean, tilt] = [-0.1, -9];
    if (this.act?.is === "throws") {
      const k = Math.max(0, 1 - since / 0.55);
      [lean, tilt] = [0.2 * k, 13 * k];
    }
    if (this.act?.is === "catches" && since > 0) {
      lean = 0.12;
      if (since > 1.2) this.act = null;
    }
    if (this.act?.is === "fixes") [lean, tilt] = [0.05, Math.sin(clock * 28) * 3];
    const k = 1 - Math.exp(-11 * dt);
    this.lean += (lean - this.lean) * k;
    this.tilt += (tilt * inward - this.tilt) * k;
    this.blush = still() ? +this.sulks : this.blush + (+this.sulks - this.blush) * (1 - Math.exp(-5 * dt));

    this.head.set(this.act?.is === "fixes" ? "editing" : this.sulks ? "blocked" : "idle");
    const far = Math.hypot(look.x - this.x, look.y - this.y) || 1;
    this.head.gaze = this.sulks || this.act?.is === "fixes" ? { x: 0.5 * inward, y: 0.9 } : { x: (look.x - this.x) / far, y: (look.y - this.y) / far };
    this.head.step(now, dt);
  }

  draw(c: CanvasRenderingContext2D) {
    const { size } = this;
    const inward = this.right ? -1 : 1;
    c.save();
    c.translate(this.x + this.lean * size * inward, this.y);
    c.rotate(((this.tilt + inward * 5) * Math.PI) / 180);
    this.head.draw(c, 0, 0, size);
    if (this.blush > 0.02) {
      const { shown } = this.head;
      c.globalAlpha = this.blush * 0.5;
      c.fillStyle = fillOf("red");
      this.eyes.forEach((e, i) => {
        const x = e.x + e.w / 2 - 0.5 + (i ? 0.07 : -0.07) + shown.turn * 0.05 + shown.eyeX * 0.03;
        c.beginPath();
        c.ellipse(x * size, (e.y + e.h - 0.43 + shown.pitch * 0.04) * size, size * 0.065, size * 0.036, 0, 0, Math.PI * 2);
        c.fill();
      });
    }
    c.restore();
  }

  /** Where it throws from and catches. */
  hand(floor: number): { x: number; y: number } {
    return { x: this.x + (this.right ? -1 : 1) * this.size * 0.32, y: Math.min(this.y + this.size * 0.36, floor) };
  }
  /** Its hands on the change it holds. */
  drawHands(c: CanvasRenderingContext2D, b: Block) {
    const r = this.size * 0.085;
    c.save();
    c.translate(b.x, b.y);
    c.rotate(b.angle);
    c.fillStyle = handOf(this.color);
    for (const side of [-1, 1]) {
      c.beginPath();
      c.ellipse(side * b.w * b.scale * 0.3, b.h * b.scale * 0.46, r * 1.2, r, 0, 0, Math.PI * 2);
      c.fill();
    }
    c.restore();
  }
}
