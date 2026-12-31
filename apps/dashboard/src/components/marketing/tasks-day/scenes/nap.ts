import { lerp, smooth } from "../../building/ticker";
import { box, drawBot, type Crew, type Ctx } from "../bots";
import { INK, IRON, SHEET, WHITE } from "../colours";
import { TAU, type World } from "../world";
import { drawBed } from "./bed";

/** Six in the evening: one lies down for three days. Tearing off a page runs the sky round once. */
export class Nap {
  readonly hour = 18.03;
  left = 3;
  /** How far round the sky is for the page just torn off, 0 when it isn't turning. */
  turn = 0;
  private torn: { n: number; t: number; dir: 1 | -1 }[] = [];
  private queue = 0;
  private idle = 0;
  private awake = 0;
  private sent = false;
  private past = false;

  constructor(private readonly v: World, private readonly crew: Crew) {}

  /** Where the calendar stands beside its hour. */
  get x() {
    return this.v.mob ? -146 : -290;
  }

  /** The calendar's size. */
  get k() {
    return this.v.fits(346, 312);
  }

  private reset() {
    Object.assign(this, { left: 3, torn: [], turn: 0, queue: 0, idle: 0, awake: 0, sent: false });
    this.v.spin = 0;
  }

  act() {
    if (this.left === 0) return this.reset();
    this.queue = Math.min(this.left, this.queue + 1);
    this.idle = 0;
  }

  step(dt: number) {
    const { v } = this;
    if (v.T > 19.6) {
      if (!this.past) {
        this.reset();
        Object.assign(this, { past: true, left: 0, awake: 1, sent: true });
      }
      return;
    }
    if (v.T < 17 || this.past) {
      if (this.past || this.left < 3 || this.turn) this.reset();
      this.past = false;
      if (v.T < 17) return;
    }
    if (v.near(17.95, 18.6) && !v.still) this.idle += dt;
    if (!this.turn && this.left > 0 && (this.queue > 0 || this.idle > (this.left === 3 ? 2.4 : 1.3))) {
      this.torn.push({ n: this.left, t: 0, dir: this.left % 2 ? 1 : -1 });
      this.left--;
      this.queue = Math.max(0, this.queue - 1);
      this.idle = 0;
      this.turn = v.still ? 0 : 0.0001;
    }
    if (this.turn) {
      this.turn += dt / 3;
      this.idle = 0;
      if (this.turn >= 1) this.turn = 0;
      v.spin = 24 * smooth(this.turn);
    }
    for (const p of this.torn) p.t += dt;
    this.torn = this.torn.filter((p) => p.t < 2 && !v.still);
    if (this.left === 0 && !this.turn) this.awake = v.still ? 1 : Math.min(1, this.awake + dt * 0.8);
    if (this.awake === 1 && !this.sent) {
      this.sent = true;
      v.send(v.spot(this.hour, 150, 150));
    }
  }

  private page(g: Ctx, n: number) {
    box(g, -112, -4, 224, 250, 10, SHEET);
    g.textAlign = "center";
    g.textBaseline = "alphabetic";
    g.fillStyle = INK;
    if (n === 0) {
      this.v.font(g, 600, 62);
      g.fillText("Time", 0, 112);
      g.fillText("to go", 0, 172);
      return;
    }
    this.v.font(g, 600, 190);
    g.fillText(String(n), 0, 178);
    this.v.font(g, 500, 21);
    g.fillText(n === 1 ? "day to go" : "days to go", 0, 220);
  }

  draw(g: Ctx) {
    const { v } = this;
    const { otto } = this.crew;
    v.at(g, this.hour, () => {
      const k = v.mob ? 0.84 * this.k : 1.12;
      g.save();
      g.translate(this.x, -312 * k + v.sunk(17.86, 17.64) * 500);
      g.scale(k, k);
      g.lineCap = "round";
      g.lineWidth = 12;
      g.strokeStyle = v.ground;
      g.beginPath();
      g.moveTo(-60, 200);
      g.lineTo(-92, 330);
      g.moveTo(60, 200);
      g.lineTo(92, 330);
      g.stroke();
      this.page(g, this.left);
      box(g, -112, -34, 224, 46, 10, IRON);
      g.fillStyle = INK;
      for (const x of [-62, 62]) {
        g.beginPath();
        g.arc(x, -11, 6, 0, TAU);
        g.fill();
      }
      for (const { n, t, dir } of this.torn) {
        g.save();
        g.translate(dir * (t * 60 + t * t * 260), -t * 210 + t * t * 620);
        g.rotate(dir * t * 1.5);
        g.scale(1, Math.cos(t * 3) * 0.25 + 0.75);
        this.page(g, n);
        g.restore();
      }
      g.restore();
      const awake = smooth(this.awake);
      const bed = v.mob ? 112 : 170;
      g.save();
      g.translate(bed, 0);
      drawBed(g, v, otto, v.mob ? 230 : 300, { empty: awake >= 0.25, blanket: WHITE });
      g.restore();
      if (awake < 0.25) return;
      const u = (awake - 0.25) / 0.75;
      drawBot(g, otto, lerp(bed - 60, bed - (v.mob ? 90 : 196), u), -lerp(60, 0, u) - Math.sin(u * Math.PI) * 90, 128, {
        ...v.look(this.hour, 20, 60),
        tilt: Math.sin(u * 6) * 8 * (1 - u),
        open: v.lids(otto.seed),
        hands: [[-0.5, -0.3], [0.5, -0.3]],
      });
    }, 560);
  }
}
