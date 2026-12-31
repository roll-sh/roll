import { clamp } from "../../building/ticker";
import { box, drawBot, type Bot, type Crew, type Ctx } from "../bots";
import { GREEN, IRON, RED, WHITE } from "../colours";
import { TAU, type World } from "../world";

interface Waiting {
  who: Bot;
  n: number;
  x: number;
  y: number;
  vy: number;
  walks: boolean;
  /** Through the barrier, and whether its call went out. */
  out: boolean;
  sent: boolean;
}
const FIRST = -64;
const APART = 70;

/** Half past three: everybody at once, but one at a time. */
export class Line {
  readonly hour = 15.47;
  private list: Waiting[] = [];
  private n = 0;
  private t = 0.6;
  private arm = 0;
  private readonly who: Bot[];

  constructor(private readonly v: World, crew: Crew, guest: Bot) {
    this.who = [crew.kit, crew.otto, crew.nova, crew.pip, crew.juno, guest];
  }

  private add(falls: boolean) {
    const x = falls ? -90 - Math.random() * (this.v.mob ? 250 : 560) : -this.list.length * 74 - 120;
    this.list.push({ who: this.who[this.n % this.who.length], n: this.n++, x, y: falls ? 520 + Math.random() * 520 : 0, vy: 0, walks: false, out: false, sent: false });
  }
  more() {
    for (let i = 0; i < 10; i++) this.add(true);
  }

  step(dt: number) {
    const { v } = this;
    if (v.T < 14.3 || (v.T > 17.2 && v.Z < 0.3)) {
      this.list = [];
      this.n = 0;
      return;
    }
    if (!this.list.length) for (let i = 0; i < 6; i++) this.add(false);
    if (v.still) {
      for (const [i, b] of this.list.entries()) Object.assign(b, { x: FIRST - i * APART, y: 0, walks: false });
      return;
    }
    this.t -= dt;
    this.arm = Math.max(0, this.arm - dt * 1.9);
    const first = this.list.find((b) => !b.out);
    if (this.t <= 0 && first && first.y <= 0 && first.x > FIRST - 12) {
      first.out = true;
      this.arm = 1;
      this.t = 1;
      if (this.list.filter((b) => !b.out).length < 7) this.add(false);
    }
    for (const [i, b] of this.list.filter((q) => !q.out).entries()) {
      if (b.y > 0) {
        b.vy += 1700 * dt;
        b.y -= b.vy * dt;
        if (b.y <= 0) {
          const bounces = b.vy > 420;
          b.vy = bounces ? b.vy * -0.32 : 0;
          b.y = bounces ? 0.1 : 0;
        }
      }
      const d = FIRST - i * APART - b.x;
      b.walks = Math.abs(d) > 2;
      b.x += clamp(d * 6, -420, 420) * dt;
    }
    for (const b of this.list) {
      if (!b.out) continue;
      b.x += (v.mob ? 210 : 260) * dt;
      b.walks = true;
      if (b.x > 70 && !b.sent) {
        b.sent = true;
        if (b.n % 2 === 0) v.send(v.spot(this.hour, b.x, 70));
      }
    }
    this.list = this.list.filter((b) => b.x < (v.mob ? 330 : 820));
  }

  draw(g: Ctx) {
    const { v } = this;
    v.at(g, this.hour, () => {
      for (const b of [...this.list].reverse()) {
        const step = b.walks ? Math.sin(v.vis * 12 + b.n) : 0;
        drawBot(g, b.who, b.x, 0, 74, { lift: b.y + Math.abs(step) * 8, tilt: step * 4, turn: 0.8, eyeX: 0.6, eyeY: b.y > 0 ? 0.8 : 0, open: v.lids(b.n * 1.7) });
      }
      box(g, -9, -128, 18, 140, 5, IRON);
      g.save();
      g.translate(0, -52);
      g.rotate(-Math.sin(clamp(this.arm * 1.15, 0, 1) * Math.PI) * 1.35);
      box(g, -6, -6, 92, 12, 6, RED);
      g.fillStyle = WHITE;
      g.fillRect(22, -6, 14, 12);
      g.fillRect(54, -6, 14, 12);
      g.restore();
      g.fillStyle = this.arm > 0.15 ? GREEN : RED;
      g.beginPath();
      g.arc(0, -108, 6.5, 0, TAU);
      g.fill();
    }, 900);
  }
}
