import { clamp, lerp } from "../../building/ticker";
import { box, drawBot, type Bot, type Crew, type Ctx } from "../bots";
import { IRON, PRINT, SHEET, WHITE, WOOL } from "../colours";
import { TAU, type World } from "../world";
import { drawBed } from "./bed";

interface Scrap {
  hour: number;
  /** Paper, a ball of it, or a parcel. */
  kind: number;
  rot: number;
  y: number;
  vy: number;
  is: "fall" | "lie" | "fly" | "gone";
  /** On its way to the bin: how far, and from where. */
  u: number;
  from: number;
}
const BIN = 2.4;
const LEFT = [1.62, 1.71, 1.83, 1.9, 1.99, 2.07, 2.16];

/** Two at night: somebody tidies up while everybody sleeps. */
export class Tidy {
  count = 0;
  scraps: Scrap[] = [];
  private hour = 0;
  private dir: 1 | -1 = 1;
  private walk = 0;
  private swing = 0;
  private lid = 0;
  private past = false;
  private readonly beds: [hour: number, who: Bot][];

  constructor(private readonly v: World, private readonly crew: Crew) {
    this.beds = [[-0.66, crew.juno], [0.66, crew.bit], [1.18, crew.otto], [-1.2, crew.kit]];
    this.reset();
  }

  private reset() {
    this.count = 0;
    this.scraps = LEFT.map((hour, i) => ({ hour, kind: i % 3, rot: i * 1.7, y: 0, vy: 0, is: "lie", u: 0, from: hour }));
  }

  /** Three things fall out of the sky, or just lie there under reduced motion. */
  drop(hour: number, up: number) {
    if (this.scraps.length > 40) return;
    for (let i = 0; i < 3; i++) {
      const at = clamp(hour + (Math.random() - 0.5) * 0.16, 1.4, 2.62);
      this.scraps.push({ hour: at, kind: Math.floor(Math.random() * 3), rot: Math.random() * 6, y: this.v.still ? 0 : up - i * 22, vy: 0, is: this.v.still ? "lie" : "fall", u: 0, from: at });
    }
  }
  mess() {
    for (let i = 0; i < 5; i++) this.drop(1.72 + Math.random() * 0.62, 420 + Math.random() * 200 + i * 60);
  }

  step(dt: number) {
    const { v } = this;
    if (v.T > 6) {
      this.scraps = [];
      this.past = true;
    } else if (this.past) {
      this.past = false;
      this.reset();
    }
    if (v.still) {
      this.hour = clamp(v.T, 0, 1.42);
      return;
    }
    const px = v.hour / v.P;
    let goal = v.T < 1.55 ? v.T : 2.02;
    let work: Scrap | undefined;
    if (v.T >= 1.5 && v.T < 3.4) {
      work = this.scraps.filter((s) => s.is === "lie").sort((a, b) => Math.abs(a.hour - this.hour) - Math.abs(b.hour - this.hour))[0];
      if (work) goal = Math.abs(work.hour - this.hour) < 50 / px ? this.hour : work.hour + ((work.hour > this.hour ? -44 : 44) / px) * (work.hour > 2.3 ? -1 : 1);
    }
    const d = goal - this.hour;
    if (Math.abs(d) > 1.9) this.hour = goal;
    const by = clamp(d * 5, -1.15, 1.15) * dt;
    this.hour += Math.abs(by) > Math.abs(d) ? d : by;
    const moving = Math.abs(d) * px > 3;
    this.walk = lerp(this.walk, moving ? 1 : 0, 1 - Math.exp(-dt * 10));
    if (moving) this.dir = d > 0 ? 1 : -1;
    this.swing = Math.max(0, this.swing - dt * 2.6);
    if (work && !moving && this.swing === 0) {
      this.swing = 1;
      this.dir = 1;
      for (const s of this.scraps) if (s.is === "lie" && Math.abs(s.hour - work.hour) < 46 / px) Object.assign(s, { is: "fly", u: 0, from: s.hour });
    }
    this.lid = Math.max(0, this.lid - dt * 4);
    for (const s of this.scraps) {
      if (s.is === "fall") {
        s.vy += dt * 1500;
        s.y -= s.vy * dt;
        s.rot += dt * 5;
        if (s.y <= 0) Object.assign(s, { y: 0, is: "lie" });
      } else if (s.is === "fly") {
        s.u += dt * 1.5;
        const u = clamp(s.u, 0, 1);
        s.hour = lerp(s.from, BIN, u);
        s.y = Math.sin(u * Math.PI) * 130 + s.u * 60;
        s.rot += dt * 9;
        if (s.u >= 1) {
          s.is = "gone";
          this.lid = 1;
          this.count++;
        }
      }
    }
    this.scraps = this.scraps.filter((s) => s.is !== "gone");
  }

  draw(g: Ctx) {
    const { v } = this;
    const night = v.t < 5.9 || v.t > 22.4;
    for (const [hour, who] of this.beds) v.at(g, hour, () => drawBed(g, v, who, 158, { empty: !night }));
    v.at(g, BIN, () => {
      g.save();
      g.translate(24, -66 - this.lid * 9);
      g.rotate(this.lid * 0.55);
      box(g, -55, -7, 62, 9, 4, SHEET);
      g.restore();
      g.fillStyle = IRON;
      g.beginPath();
      g.moveTo(-26, -62);
      g.lineTo(26, -62);
      g.lineTo(20, 6);
      g.lineTo(-20, 6);
      g.fill();
      g.fillStyle = WOOL;
      for (const x of [-11, 0, 11]) g.fillRect(x - 1.5, -52, 3, 44);
    });
    for (const s of this.scraps) {
      v.at(g, s.hour, () => {
        g.translate(0, -s.y - 9);
        g.rotate(s.rot);
        if (s.kind === 0) {
          g.fillStyle = WHITE;
          g.fillRect(-9, -11, 18, 22);
          g.fillStyle = PRINT;
          for (const y of [-6, -1, 4]) g.fillRect(-5, y, 10, 2);
        } else if (s.kind === 1) {
          g.fillStyle = SHEET;
          g.beginPath();
          for (let i = 0; i < 7; i++) {
            const r = i % 2 ? 11 : 8.5;
            g.lineTo(Math.cos((i / 7) * TAU) * r, Math.sin((i / 7) * TAU) * r);
          }
          g.fill();
        } else {
          g.fillStyle = IRON;
          g.fillRect(-8, -8, 16, 16);
          g.fillStyle = WOOL;
          g.fillRect(-8, -2, 16, 4);
        }
      });
    }
    const { dir } = this;
    v.at(g, this.hour, () => {
      const step = Math.sin(v.vis * 13) * this.walk;
      const hop = Math.abs(step) * 7;
      const sweep = this.swing > 0 ? Math.sin((1 - this.swing) * Math.PI) : 0;
      const look = this.walk < 0.2 && this.swing === 0 ? v.look(this.hour, 0, 60) : { turn: dir * 0.8, eyeX: dir * 0.5, eyeY: 0.7 };
      g.save();
      g.translate(52 * dir, -34 - hop * 0.4);
      g.rotate(dir * (0.2 - sweep * 0.9 + step * 0.06));
      box(g, -3.5, -72, 7, 92, 3, IRON);
      g.fillStyle = SHEET;
      g.beginPath();
      g.moveTo(-9, 14);
      g.lineTo(9, 14);
      g.lineTo(18, 36);
      g.lineTo(-18, 36);
      g.fill();
      g.restore();
      const hands: [number, number][] = [[0.41 * dir, -0.36 - sweep * 0.06], [0.47 * dir, -0.2 + sweep * 0.05]];
      // Its own turn to sleep comes when the others get up.
      const up = v.T < 3.6 || v.T > 23.2;
      drawBot(g, this.crew.pip, 0, 0, 122, { ...look, tilt: step * 4 + sweep * 5 * dir, lift: hop, open: up ? v.lids(1.3) : 0, hands });
    });
  }
}
