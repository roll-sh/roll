import { clamp, lerp, smooth } from "../../building/ticker";
import { drawBot, type Crew, type Ctx, type Pose } from "../bots";
import { RED, WHITE } from "../colours";
import { TAU, type World } from "../world";

export const STEPS: [string, string][] = [["Take", "the order"], ["Charge", "the card"], ["Print", "the label"], ["Send", "the email"], ["Call", "the courier"]];
const LAST = STEPS.length - 1;
export const COUNT = ["zero", "one", "two", "three", "four", "five"];
/** The first try and roll's three retries (`default_retries` in crates/tasks). */
const TRIES = 4;
/** The step that fails by itself, and how often. */
const TRIPS_ON = 3;
const TRIPS = 2;
/** When the steps go into the ground: nobody climbs then. */
const DOWN = [13.95, 14.17] as const;

type Mode = "wait" | "hop" | "fall" | "dazed" | "aside" | "done";
const each = <T,>(v: T): T[] => STEPS.map(() => v);

/** Seven past one: a long job up a flight of steps. It trips, and tries again from the step it had reached. */
export class Stairs {
  readonly hour = 13.2;
  /** A step's width and height, and where the first one starts. */
  width = 150;
  rise = 66;
  x0 = 0;
  mode: Mode = "wait";
  /** The step it stands on, -1 on the ground. */
  pos = -1;
  tries = each(0);
  /** The steps somebody took away. */
  gone = each(false);
  private size = 118;
  /** Seconds left of what it's doing. */
  private t = 0.7;
  private wait = 1;
  /** How far down each step is. */
  private down = each(0);
  private slips = TRIPS;
  private ended = 0;
  private rang = { step: -1, left: 0 };
  private past = false;

  constructor(private readonly v: World, private readonly crew: Crew) {}

  private reset() {
    Object.assign(this, { pos: -1, mode: "wait", t: 0.7, tries: each(0), down: each(0), gone: each(false), slips: TRIPS, rang: { step: -1, left: 0 } });
  }

  toggle(i: number) {
    if (i <= this.pos && !this.v.still) {
      this.v.speak("steps", "That one is finished. Its result is kept, so it doesn’t run again.");
      this.rang = { step: i, left: 1 };
      return;
    }
    this.gone[i] = !this.gone[i];
    this.slips = 0;
    if (this.gone[i] || this.mode !== "aside") return;
    this.mode = "wait";
    this.t = 0.5;
    this.tries[i] = 0;
  }

  /** The step the button takes away. */
  get target() {
    return Math.min(LAST, this.mode === "hop" ? this.pos + 2 : this.pos + 1);
  }

  act() {
    if (this.v.still) {
      const gone = this.gone.indexOf(true);
      return this.toggle(gone < 0 ? TRIPS_ON : gone);
    }
    if (this.mode === "done") return this.reset();
    const gone = this.gone.indexOf(true);
    if (gone >= 0) this.toggle(gone);
    else if (this.pos < LAST) this.toggle(this.target);
  }

  step(dt: number) {
    const { v } = this;
    this.width = v.mob ? Math.min(118, (v.w * 0.95) / 5 / v.P0) : 150;
    this.rise = v.mob ? clamp(((v.rim0 - 345) / v.P0 - 52) / 4, 24, 52) : Math.min(66, (v.rim0 - 64 - 130 * v.P0) / 5 / v.P0);
    this.x0 = v.mob ? -this.width * 2.5 : -this.width * 2.5 + 110;
    this.size = v.mob ? 96 : 118;
    if (v.T > 15.6) {
      if (!this.past) {
        this.reset();
        Object.assign(this, { past: true, pos: LAST, mode: "done", ended: v.now, tries: each(1), slips: 0 });
        this.tries[TRIPS_ON] = TRIPS + 1;
      }
      return;
    }
    if (v.T < 12.3 || this.past) {
      if (this.past || this.pos >= 0 || this.tries[0]) this.reset();
      this.past = false;
      if (v.T < 12.3) return;
    }
    if (v.still) {
      // No climbing: how it ends, at once.
      const gone = this.gone.indexOf(true);
      this.pos = gone < 0 ? LAST : gone - 1;
      this.mode = gone < 0 ? "done" : "aside";
      this.tries = this.tries.map((_, i) => (gone < 0 ? (i === TRIPS_ON ? TRIPS + 1 : 1) : i < gone ? 1 : i === gone ? TRIES : 0));
      this.down = this.gone.map(Number);
      return;
    }
    if (v.T > DOWN[0] && !v.mob) {
      if (this.mode !== "done" && this.mode !== "aside") Object.assign(this, { mode: "wait", t: 0.4 });
      return;
    }
    this.rang.left = Math.max(0, this.rang.left - dt * 2);
    const next = this.pos + 1;
    const slip = next === TRIPS_ON && this.slips > 0;
    const slipping = slip && ((this.mode === "hop" && this.t < 0.3) || this.mode === "fall" || (this.mode === "dazed" && this.t > 0.5));
    for (let i = 0; i <= LAST; i++) this.down[i] += ((this.gone[i] || (slipping && i === TRIPS_ON) ? 1 : 0) - this.down[i]) * (1 - Math.exp(-dt * 13));
    if (v.T < 13.1 && this.pos < 0 && this.mode === "wait") return;
    if (this.mode === "done" || this.mode === "aside") return;
    this.t -= dt;
    if (this.t > 0) return;
    if (this.mode === "wait") {
      this.mode = "hop";
      this.t = 0.52;
      this.tries[next]++;
    } else if (this.mode === "hop") {
      if (this.gone[next] || slip) {
        this.mode = "fall";
        this.t = 0.8;
      } else {
        this.pos = next;
        this.mode = next === LAST ? "done" : "wait";
        this.t = 0.42;
        if (next === LAST) {
          this.ended = v.now;
          v.send(v.spot(this.hour, this.x0 + 4.5 * this.width, this.rise * 5 + 80));
        }
      }
    } else if (this.mode === "fall") {
      if (this.gone[next] && this.tries[next] >= TRIES) this.mode = "aside";
      else {
        this.mode = "dazed";
        // Longer after every try, as roll's backoff does.
        this.wait = this.t = 0.8 + this.tries[next] * 0.55;
      }
    } else {
      if (slip) this.slips--;
      this.mode = "wait";
      this.t = 0.12;
    }
  }

  /** How high a step is. Its name has to fit on the first. */
  top(i: number) {
    return (this.v.mob ? 52 : this.rise) + this.rise * i;
  }

  private place(i: number): [number, number] {
    return i < 0 ? [this.x0 - this.width * (this.v.mob ? 0.1 : 0.5), 0] : [this.x0 + (i + 0.5) * this.width, this.top(i)];
  }

  private drawSteps(g: Ctx) {
    const { v, width, x0 } = this;
    const { bit } = this.crew;
    g.textAlign = "left";
    g.textBaseline = "alphabetic";
    for (const [i, name] of STEPS.entries()) {
      const done = i <= this.pos;
      const down = this.down[i];
      const shake = this.rang.step === i ? Math.sin(this.rang.left * 30) * 3 * this.rang.left : 0;
      const top = this.top(i) * (1 - 0.86 * down);
      const x = x0 + i * width + shake;
      g.fillStyle = done ? "#5c5c5c" : i % 2 ? "#3f3f3f" : "#444444";
      g.fillRect(x, -top, width + 0.6, top + 90);
      g.fillStyle = done ? bit.fill : down > 0.4 ? RED : "#8a8a8a";
      g.fillRect(x, -top, width + 0.6, 5);
      if (down >= 0.5) continue;
      const left = x + (v.mob ? 8 : 14);
      g.fillStyle = WHITE;
      v.font(g, 600, 17);
      g.fillText(name[0], left, -top + 29);
      g.fillText(name[1], left, -top + 48);
      // The first step is too low for a third line.
      if (i === 0 || (!done && !(i === this.pos + 1 && this.tries[i] > 0))) continue;
      v.font(g, 400, v.mob ? 15 : 14);
      g.globalAlpha = 0.8;
      g.fillText(this.tries[i] < 2 ? "ran once" : v.mob ? `${COUNT[this.tries[i]]} tries` : `tried ${COUNT[this.tries[i]]} times`, left, -top + 71);
      g.globalAlpha = 1;
    }
  }

  draw(g: Ctx) {
    const { v } = this;
    const { bit } = this.crew;
    v.at(g, this.hour, () => {
      const sunk = v.sunk(...DOWN) * (this.rise * 5 + 240);
      g.save();
      g.translate(0, sunk);
      this.drawSteps(g);
      g.restore();
      let [x, y] = this.place(this.pos);
      y -= sunk;
      const [nx, ny] = this.place(Math.min(LAST, this.pos + 1));
      let pose: Pose = { ...v.look(this.hour, x, y + 60), open: v.lids(bit.seed) };
      let hands: [number, number][] = [[-0.5, -0.24], [0.5, -0.24]];
      if (this.mode === "wait") {
        const crouch = Math.max(0, 0.16 - this.t);
        pose = { ...pose, turn: 0.7, eyeX: 0.6, eyeY: -0.5, sy: 1 - crouch * 0.9, sx: 1 + crouch * 0.6 };
      } else if (this.mode === "hop") {
        const u = 1 - this.t / 0.52;
        x = lerp(x, nx, u);
        y = lerp(y, ny, u) + Math.sin(u * Math.PI) * 46;
        pose = { ...pose, turn: 0.8, eyeX: 0.7, eyeY: u > 0.6 ? 0.8 : -0.6, tilt: 6 - u * 8, sy: 1 + Math.sin(u * Math.PI) * 0.06 };
      } else if (this.mode === "fall") {
        const u = 1 - this.t / 0.8;
        x = lerp(nx, x, smooth(u * 1.05));
        y = u < 0.35 ? lerp(ny, y - 24, (u / 0.35) ** 2) : y - 24 + Math.sin(((u - 0.35) / 0.65) * Math.PI) * 78 + 24 * smooth((u - 0.35) / 0.5);
        pose = { roll: -TAU * smooth(u), eyeY: -0.6, sx: 1.03 };
        hands = [[-0.52, -0.7], [0.52, -0.2]];
      } else if (this.mode === "dazed") {
        const u = 1 - this.t / this.wait;
        const up = smooth(u * 2.2);
        pose = { open: u < 0.55 ? 0 : v.lids(bit.seed), tilt: Math.sin(u * 22) * 7 * (1 - u), sy: 0.88 + up * 0.12, sx: 1.1 - up * 0.1, turn: u > 0.6 ? 0.8 : 0, eyeX: 0.4 };
      } else if (this.mode === "aside") pose.tilt = 7;
      else {
        const u = (v.now - this.ended) % 3.2;
        if (u < 0.5 && !v.still) y += Math.sin((u / 0.5) * Math.PI) * 34;
        hands = [[-0.5, -0.62], [0.5, -0.62]];
      }
      drawBot(g, bit, x, -y, this.size, { ...pose, hands });
      if (this.mode === "dazed") {
        g.fillStyle = RED;
        for (let i = 0; i < 3; i++) {
          const a = v.vis * 5 + (i * TAU) / 3;
          g.beginPath();
          g.arc(x + Math.cos(a) * 48, -y - this.size * 0.98 + Math.sin(a) * 11, 4.5, 0, TAU);
          g.fill();
        }
      } else if (this.mode === "aside") {
        g.fillStyle = RED;
        v.font(g, 600, 40);
        g.textAlign = "center";
        g.fillText("?", x + 30, -y - this.size - 8 - Math.abs(Math.sin(v.vis * 2.4)) * 6);
      }
    }, 640);
  }
}
