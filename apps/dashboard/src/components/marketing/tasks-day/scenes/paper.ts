import { clamp, lerp, smooth } from "../../building/ticker";
import { box, drawBot, drawHand, type Crew, type Ctx, type Pose } from "../bots";
import { BLUE, INK, IRON, PRINT, SHEET, WHITE } from "../colours";
import { TAU, type World } from "../world";

/** How far down a paper is (it lies there at 1), and where and how crooked it lands. */
interface Paper {
  u: number;
  x: number;
  r: number;
}

function drawPaper(g: Ctx, W = 74) {
  g.fillStyle = WHITE;
  g.fillRect(-W / 2, -W * 0.64, W, W * 1.28);
  g.fillStyle = INK;
  g.fillRect(-W * 0.38, -W * 0.52, W * 0.76, W * 0.13);
  g.fillStyle = PRINT;
  g.fillRect(-W * 0.38, -W * 0.28, W * 0.34, W * 0.36);
  for (let i = 0; i < 5; i++) g.fillRect(i < 3 ? W * 0.03 : -W * 0.38, -W * 0.28 + i * W * 0.15, i < 3 ? W * 0.35 : W * 0.76, W * 0.05);
}

/** Nine in the morning: the paper falls through the letterbox. */
export class Letterbox {
  readonly hour = 9;
  private papers: Paper[] = [];
  private flap = 0;
  private sent = false;
  private read = 0;
  private jump = 0;
  private past = false;

  constructor(private readonly v: World, private readonly crew: Crew) {}

  /** Where the door stands beside its hour. */
  get x() {
    return this.v.mob ? 88 : 325;
  }

  /** The door's size. */
  get k() {
    return this.v.fits(372, 290);
  }

  send() {
    if (this.papers.length > 12) this.papers.splice(1, 1);
    this.papers.push({ u: 0, x: (Math.random() - 0.5) * 40, r: (Math.random() - 0.5) * 0.5 });
    if (!this.v.still) this.flap = 1;
  }

  step(dt: number) {
    const { v } = this;
    if (v.T > 11.5) {
      if (!this.past) Object.assign(this, { past: true, papers: [{ u: 1, x: 0, r: 0.1 }], read: 1, jump: 0, flap: 0 });
      return;
    }
    if (v.T < 8.2 || this.past) {
      Object.assign(this, { past: false, papers: [], sent: false, read: 0 });
      if (v.T < 8.2) return;
    }
    if (v.T >= 8.985 && !this.sent) {
      this.sent = true;
      this.send();
    }
    if (v.still) {
      for (const p of this.papers) p.u = 1;
      this.read = this.papers.length ? 1 : 0;
      return;
    }
    let through = false;
    for (const p of this.papers) {
      if (p.u === 1) continue;
      p.u = Math.min(1, p.u + dt / 1.25);
      if (p.u < 0.45) through = true;
      if (p.u === 1) this.jump = 1;
    }
    this.flap = lerp(this.flap, through ? 1 : 0, 1 - Math.exp(-dt * 14));
    this.jump = Math.max(0, this.jump - dt * 2.2);
    if (this.papers.some((p) => p.u === 1)) this.read = Math.min(1, this.read + dt * 0.7);
  }

  draw(g: Ctx) {
    const { v, x } = this;
    v.at(g, this.hour, () => {
      g.save();
      g.translate(x * (1 - this.k), v.sunk(9.55, 9.77) * 480);
      g.scale(this.k, this.k);
      box(g, x - 122, -372, 244, 390, 6, SHEET);
      box(g, x - 104, -354, 208, 370, 2, "#5c5c5c");
      g.fillStyle = "#4a4a4a";
      g.fillRect(x - 82, -330, 164, 130);
      g.fillRect(x - 82, -122, 164, 96);
      g.fillStyle = "#2b2b2b";
      g.fillRect(x - 74, -322, 148, 114);
      g.fillStyle = "#4a4a4a";
      g.fillRect(x - 3, -322, 6, 114);
      g.fillStyle = BLUE;
      g.beginPath();
      g.arc(x + 84, -166, 9, 0, TAU);
      g.fill();
      box(g, x - 62, -183, 124, 34, 5, INK);
      const falling = this.papers.filter((p) => p.u < 1);
      const lying = this.papers.filter((p) => p.u === 1);
      for (const p of falling) {
        if (p.u >= 0.45) continue;
        g.save();
        g.beginPath();
        g.rect(x - 60, -166, 120, 400);
        g.clip();
        g.translate(x, -166 - 48 + (p.u / 0.45) * 78);
        drawPaper(g);
        g.restore();
      }
      g.save();
      g.translate(x, -178);
      g.scale(1, 1 - this.flap * 0.75);
      box(g, -54, 0, 108, 24, 3, PRINT);
      g.restore();
      box(g, x - 130, -9, 260, 14, 5, IRON);
      for (const [i, p] of lying.entries()) {
        // The first one is being read.
        if (i === 0 && this.read > 0.35) continue;
        g.save();
        g.translate(x + p.x, -12 - i * 3.5);
        g.transform(1, 0, p.r, 0.24, 0, 0);
        drawPaper(g, 84);
        g.restore();
      }
      for (const p of falling) {
        if (p.u < 0.45) continue;
        const u = (p.u - 0.45) / 0.55;
        g.save();
        g.translate(x + p.x * u + Math.sin(u * 7) * 20 * (1 - u), -136 + u * u * 122);
        g.rotate(Math.sin(u * 7) * 0.3);
        g.transform(1, 0, p.r * u, lerp(1, 0.24, u ** 3), 0, 0);
        drawPaper(g, 74 + u * 10);
        g.restore();
      }
      g.restore();
      const { juno } = this.crew;
      const up = smooth((this.read - 0.35) / 0.5);
      const hop = Math.sin(this.jump * Math.PI) * 26;
      const at = x - (v.mob ? 176 : 208);
      const line = (v.vis * 0.55) % 1;
      let look: Pose = v.look(this.hour, at, 60);
      if (falling.length) look = { turn: 0.9, eyeX: 0.7, eyeY: -0.2 };
      else if (up > 0.5) look = { turn: lerp(-0.4, 0.4, line), eyeX: lerp(-0.8, 0.8, line), eyeY: 0.5, pitch: 1 };
      const squash = this.jump ? Math.sin(clamp((1 - this.jump) * 3, 0, 1) * Math.PI) * 0.05 : 0;
      drawBot(g, juno, at, 0, 150, { ...look, lift: hop, tilt: this.jump * 5, open: v.lids(juno.seed), sy: 1 - squash });
      if (up <= 0) return;
      g.save();
      g.translate(at, -24 - hop + (1 - up) * 40);
      g.rotate(Math.sin(v.vis * 1.1) * 0.02);
      g.scale(1.25, 0.74);
      drawPaper(g, 92);
      g.restore();
      for (const s of [-1, 1]) drawHand(g, juno, at + s * 60, -24 - hop, 150);
    });
  }
}
